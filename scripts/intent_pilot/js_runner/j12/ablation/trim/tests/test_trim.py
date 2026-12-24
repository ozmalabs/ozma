#!/usr/bin/env python3
"""Tests for the J12 allocator-trim diagnostic and Rust Node-API addon."""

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
TRIM = HERE.parent
ABLATION = TRIM.parent
sys.path.insert(0, str(TRIM))
sys.path.insert(0, str(ABLATION))
import trim_diagnostic as trim  # noqa: E402

RESULTS = TRIM / "results"
SENSITIVE_PATTERNS = (
    r"/tmp/",
    r"/home/",
    r"/applications/",
    r"Bearer\s",
    r"HOME=",
)
RAW_CONTENT_MARKERS = ("const record_", "const long_", 'name:"sample"')
MALLINFO_KEYS = trim.MALLINFO_KEYS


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


class AddonTests(unittest.TestCase):
    def test_addon_loads_glibc_info_and_allocator_calls(self):
        self.assertTrue(trim.ADDON.is_file())
        host = trim.host_glibc_info()
        self.assertTrue(host["glibc_available"], host)
        engine = trim.base.DEFAULT_ENGINE24.resolve(strict=True)
        script = (
            "const path = process.argv[1];"
            "const m = {exports:{}};"
            "process.dlopen(m, path);"
            "const t = m.exports;"
            "const info = t.glibcInfo();"
            "const before = t.mallinfo2();"
            "const code = t.malloc_trim(0);"
            "const after = t.mallinfo2();"
            "console.log(JSON.stringify({info, before, code, after}));"
        )
        proc = subprocess.run(
            [str(engine), "-e", script, str(trim.ADDON)],
            capture_output=True,
            text=True,
            timeout=20,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr[-1000:])
        payload = json.loads(proc.stdout.strip())
        info = payload["info"]
        self.assertEqual(info["glibc_version"], host["libc_version"])
        self.assertTrue(info["glibc_available"])
        self.assertTrue(info["malloc_trim_available"])
        self.assertTrue(info["mallinfo2_available"])
        self.assertFalse(info["automatic_action"])
        self.assertEqual(info["size_t_bytes"], 8)
        self.assertEqual(info["mallinfo2_size_bytes"], 80)
        self.assertIsInstance(payload["code"], int)
        self.assertGreaterEqual(payload["code"], 0)
        for snap in (payload["before"], payload["after"]):
            self.assertEqual(set(snap.keys()), set(MALLINFO_KEYS))
            for key in MALLINFO_KEYS:
                self.assertIsInstance(snap[key], int)
                self.assertNotIsInstance(snap[key], bool)
                self.assertGreaterEqual(snap[key], 0)

    def test_addon_fingerprint_and_host_glibc(self):
        info = trim.addon_fingerprint()
        self.assertEqual(info["basename"], "ozma_trim.node")
        self.assertEqual(len(info["sha256"]), 64)
        self.assertGreater(info["bytes"], 0)
        self.assertEqual(info["exports"], ["glibcInfo", "mallinfo2", "malloc_trim"])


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
            "setTimeout(() => { process.exit(0); }, 1000);\n",
            encoding="utf-8",
        )
        env = {
            "HOME": str(home),
            "TMPDIR": str(tmp),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "OZMA_J12_TRIM_PROBE": "1",
            "OZMA_J12_TRIM_DIR": str(control),
            **env_extra,
        }
        engine = trim.base.DEFAULT_ENGINE24.resolve(strict=True)
        proc = subprocess.Popen(
            [
                str(engine),
                "--expose-gc",
                "--require",
                str(trim.PROBE),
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

    def assert_snapshots_nonnegative(self, response: dict):
        self.assertTrue(response["addon_loaded"])
        self.assertIsNone(response["addon_error"])
        self.assertTrue(response["addon_info"]["glibc_available"])
        self.assertFalse(response["addon_info"]["automatic_action"])
        snap = response["mallinfo2"]
        for key in MALLINFO_KEYS:
            self.assertIsInstance(snap[key], int)
            self.assertGreaterEqual(snap[key], 0)

    def test_app_trim_only_and_gc_then_trim(self):
        for action in ("trim", "gc_then_trim"):
            with self.subTest(action=action), tempfile.TemporaryDirectory(
                prefix="j12-trim-app-", dir="/tmp/opencode"
            ) as tmp:
                tmp_path = Path(tmp)
                proc, control = self.run_fixture(
                    tmp_path, "index.js", {"COPILOT_RUN_APP": "1"}
                )
                try:
                    ident = wait_json(
                        control / "identity_app.json",
                        lambda item: item.get("schema") == 1,
                    )
                    self.assertIsNotNone(ident)
                    self.assertEqual(ident["role"], "app")
                    self.assertTrue(ident["app_isolate"])
                    self.assert_snapshots_nonnegative(ident)
                    write_json(control / "request_app.json", {"request_id": 1})
                    first = wait_json(
                        control / "response_app.json",
                        lambda item: item.get("request_id") == 1,
                    )
                    self.assertIsNotNone(first)
                    self.assertEqual(first["gc_invoked_count"], 0)
                    self.assertEqual(first["trim_invoked_count"], 0)
                    self.assert_snapshots_nonnegative(first)

                    write_json(
                        control / "trigger.json",
                        {"action": action, "pad": 0},
                    )
                    result = wait_json(
                        control / "trigger_result.json",
                        lambda item: item.get("schema") == 1,
                    )
                    self.assertIsNotNone(result)
                    self.assertTrue(result["applied"])
                    self.assertEqual(result["action"], action)
                    self.assertEqual(result["role"], "app")
                    self.assertTrue(result["app_isolate"])
                    self.assertIsNone(result["trigger_error"])
                    self.assertEqual(result["trim_invoked_count"], 1)
                    self.assertIsInstance(result["trigger_trim_return_code"], int)
                    self.assertGreaterEqual(result["trigger_trim_return_code"], 0)
                    for key in (
                        "mallinfo2_before",
                        "mallinfo2_after_trim",
                        "mallinfo2_after_action",
                    ):
                        for field in MALLINFO_KEYS:
                            self.assertGreaterEqual(result[key][field], 0)
                    if action == "trim":
                        self.assertEqual(result["gc_invoked_count"], 0)
                        self.assertIsNone(result["trigger_gc_method"])
                        self.assertIsNone(result["mallinfo2_after_gc"])
                    else:
                        self.assertEqual(result["gc_invoked_count"], 1)
                        self.assertEqual(result["trigger_gc_method"], "global.gc")
                        self.assertIsNotNone(result["mallinfo2_after_gc"])
                        for field in MALLINFO_KEYS:
                            self.assertGreaterEqual(
                                result["mallinfo2_after_gc"][field], 0
                            )

                    write_json(control / "request_app.json", {"request_id": 2})
                    second = wait_json(
                        control / "response_app.json",
                        lambda item: item.get("request_id") == 2,
                    )
                    self.assertIsNotNone(second)
                    self.assertEqual(second["trim_invoked_count"], 1)
                    self.assertEqual(
                        second["gc_invoked_count"], 1 if action == "gc_then_trim" else 0
                    )
                    self.assertTrue(second["trigger_applied"])
                    self.assert_snapshots_nonnegative(second)

                    # Second trigger must not re-run the action.
                    write_json(
                        control / "trigger.json",
                        {"action": action, "pad": 0},
                    )
                    time.sleep(0.1)
                    write_json(control / "request_app.json", {"request_id": 3})
                    third = wait_json(
                        control / "response_app.json",
                        lambda item: item.get("request_id") == 3,
                    )
                    self.assertIsNotNone(third)
                    self.assertEqual(third["trim_invoked_count"], 1)
                    self.assertEqual(
                        third["gc_invoked_count"], 1 if action == "gc_then_trim" else 0
                    )

                    out, err = proc.communicate(timeout=5)
                    self.assertEqual(proc.returncode, 0, err[-1000:])
                    final = read_json(control / "final_app.json")
                    self.assertEqual(final["trim_invoked_count"], 1)
                    self.assertEqual(
                        final["gc_invoked_count"], 1 if action == "gc_then_trim" else 0
                    )
                    self.assert_snapshots_nonnegative(final)
                    self.assertNotIn(str(control), json.dumps(final))
                finally:
                    if proc.poll() is None:
                        proc.kill()
                        proc.wait(timeout=3)

    def test_parent_never_acts_and_probe_inert_without_opt_in(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-trim-parent-", dir="/tmp/opencode"
        ) as tmp:
            proc, control = self.run_fixture(Path(tmp), "npm-loader.js", {})
            try:
                ident = wait_json(
                    control / "identity_parent.json",
                    lambda item: item.get("schema") == 1,
                )
                self.assertIsNotNone(ident)
                self.assertEqual(ident["role"], "parent")
                self.assertFalse(ident["app_isolate"])
                write_json(control / "trigger.json", {"action": "trim", "pad": 0})
                time.sleep(0.15)
                write_json(control / "request_parent.json", {"request_id": 1})
                response = wait_json(
                    control / "response_parent.json",
                    lambda item: item.get("request_id") == 1,
                )
                self.assertIsNotNone(response)
                self.assertEqual(response["gc_invoked_count"], 0)
                self.assertEqual(response["trim_invoked_count"], 0)
                self.assertFalse(response["trigger_applied"])
                self.assertFalse((control / "trigger_result.json").exists())
                out, err = proc.communicate(timeout=5)
                self.assertEqual(proc.returncode, 0, err[-1000:])
                final = read_json(control / "final_parent.json")
                self.assertEqual(final["gc_invoked_count"], 0)
                self.assertEqual(final["trim_invoked_count"], 0)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=3)

        with tempfile.TemporaryDirectory(
            prefix="j12-trim-off-", dir="/tmp/opencode"
        ) as tmp:
            tmp_path = Path(tmp)
            home = tmp_path / "home"
            home.mkdir()
            control = tmp_path / "control"
            control.mkdir()
            script = tmp_path / "index.js"
            script.write_text("setTimeout(() => process.exit(0), 80);\n")
            env = {
                "HOME": str(home),
                "TMPDIR": str(tmp),
                "PATH": "/usr/bin:/bin",
                "LANG": "C.UTF-8",
                "COPILOT_RUN_APP": "1",
                "OZMA_J12_TRIM_DIR": str(control),
            }
            engine = trim.base.DEFAULT_ENGINE24.resolve(strict=True)
            proc = subprocess.run(
                [
                    str(engine),
                    "--expose-gc",
                    "--require",
                    str(trim.PROBE),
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
    def test_small_three_arm_trim_pair(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-trim-test-", dir="/tmp/opencode"
        ) as tmp:
            proc = subprocess.run(
                [
                    sys.executable,
                    str(TRIM / "trim_diagnostic.py"),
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
            summary = read_json(Path(tmp) / "trim_smoke_summary.json")
            self.assertTrue(summary["all_checks_ok"], summary["checks"])
            self.assertTrue(summary["forbidden_pattern_scan"]["clean"])
            self.assertTrue(summary["host_glibc"]["glibc_available"])
            self.assertTrue(summary["addon"]["basename"] == "ozma_trim.node")
            self.assertEqual(len(summary["trial_summaries"]), 3)
            by_arm = {t["arm"]: t for t in summary["trial_summaries"]}
            self.assertEqual(set(by_arm), set(trim.ARMS))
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
                    trim.SAMPLE_LABELS,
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
                        js = sample[side]["js"]
                        for key in trim.JS_NUMERIC_KEYS:
                            self.assertIn(key, js)
                        self.assertTrue(js["addon_loaded"])
                        self.assertTrue(js["addon_info"]["glibc_available"])
                        self.assertFalse(js["addon_info"]["automatic_action"])
                        for field in MALLINFO_KEYS:
                            self.assertIn(field, js["mallinfo2"])
                            self.assertGreaterEqual(js["mallinfo2"][field], 0)
                self.assertEqual(
                    trial["final_status"]["parent"]["gc_invoked_count"], 0
                )
                self.assertEqual(
                    trial["final_status"]["parent"]["trim_invoked_count"], 0
                )
                self.assertTrue(trial["workspace"]["disposable_cleaned"])
                if arm == "no_action":
                    self.assertFalse(trial["trigger"]["trigger_file_written"])
                    self.assertIsNone(trial["trigger"]["trim_return_code"])
                    self.assertEqual(
                        trial["app_gc_invoked_counts_by_label"]["after_26"], 0
                    )
                    self.assertEqual(
                        trial["app_trim_invoked_counts_by_label"]["after_26"], 0
                    )
                    self.assertEqual(
                        trial["final_status"]["app"]["gc_invoked_count"], 0
                    )
                    self.assertEqual(
                        trial["final_status"]["app"]["trim_invoked_count"], 0
                    )
                elif arm == "trim_only":
                    self.assertTrue(trial["trigger"]["trigger_file_written"])
                    self.assertGreaterEqual(
                        trial["trigger"]["trim_return_code"], 0
                    )
                    self.assertEqual(
                        trial["app_gc_invoked_counts_by_label"]["after_action"], 0
                    )
                    self.assertEqual(
                        trial["app_trim_invoked_counts_by_label"]["after_action"], 1
                    )
                    self.assertEqual(
                        trial["final_status"]["app"]["gc_invoked_count"], 0
                    )
                    self.assertEqual(
                        trial["final_status"]["app"]["trim_invoked_count"], 1
                    )
                else:
                    self.assertTrue(trial["trigger"]["trigger_file_written"])
                    self.assertGreaterEqual(
                        trial["trigger"]["trim_return_code"], 0
                    )
                    self.assertEqual(
                        trial["app_gc_invoked_counts_by_label"]["after_action"], 1
                    )
                    self.assertEqual(
                        trial["app_trim_invoked_counts_by_label"]["after_action"], 1
                    )
                    self.assertEqual(
                        trial["final_status"]["app"]["gc_invoked_count"], 1
                    )
                    self.assertEqual(
                        trial["final_status"]["app"]["trim_invoked_count"], 1
                    )
                    self.assertIsNotNone(
                        trial["timings"]["gc_call_ms"]
                    )
                if arm != "no_action":
                    self.assertIsNotNone(trial["timings"]["trim_call_ms"])
                    self.assertIsNotNone(
                        trial["timings"]["trigger_wall_s"]
                    )
            serialized = json.dumps(summary, sort_keys=True)
            for pattern in SENSITIVE_PATTERNS:
                self.assertIsNone(re.search(pattern, serialized))
            for marker in RAW_CONTENT_MARKERS:
                self.assertNotIn(marker, serialized)


class StoredResultsTests(unittest.TestCase):
    def assert_sanitized(self, path: Path) -> None:
        self.assertLess(path.stat().st_size, 2 * 1024 * 1024, path.name)
        text = path.read_text(encoding="utf-8")
        for pattern in SENSITIVE_PATTERNS:
            self.assertIsNone(re.search(pattern, text), f"{path.name}: {pattern}")
        for marker in RAW_CONTENT_MARKERS:
            self.assertNotIn(marker, text, path.name)

    def test_stored_trim_smoke_if_present(self):
        path = RESULTS / "trim_smoke_summary.json"
        if not path.exists():
            self.skipTest("stored trim smoke summary not generated")
        self.assert_sanitized(path)
        summary = read_json(path)
        self.assertTrue(summary["all_checks_ok"], summary["checks"])
        self.assertEqual(summary["mode"], "smoke")
        self.assertEqual(len(summary["trial_summaries"]), 3)
        for trial_path in sorted(
            (RESULTS / "trim_smoke_trials").glob("*.json")
        ):
            self.assert_sanitized(trial_path)

    def test_stored_trim_full_if_present(self):
        path = RESULTS / "trim_summary.json"
        if not path.exists():
            self.skipTest("stored trim full summary not generated")
        self.assert_sanitized(path)
        summary = read_json(path)
        self.assertTrue(summary["all_checks_ok"], summary["checks"])
        self.assertEqual(summary["mode"], "full")
        self.assertEqual(summary["design"]["arms"], list(trim.ARMS))
        self.assertEqual(summary["design"]["turns_before_idle"], 25)
        self.assertEqual(summary["design"]["extra_turn"], 26)
        self.assertEqual(summary["design"]["lines_per_response"], 1000)
        self.assertEqual(
            summary["design"]["schedule_s"],
            {"before_trigger": 2.0, "post_action_1": 1.0, "post_action_5": 5.0},
        )
        self.assertEqual(
            [(item["arm"], item["pass"]) for item in summary["design"]["sequence"]],
            trim.FULL_SEQUENCE,
        )
        self.assertEqual(len(summary["trial_summaries"]), 6)
        self.assertFalse(summary["claim_of_benefit"])
        self.assertFalse(summary["performance_claims"])
        self.assertTrue(summary["package_unchanged"])
        self.assertTrue(summary["host_glibc"]["glibc_available"])
        self.assertEqual(summary["addon"]["basename"], "ozma_trim.node")
        self.assertTrue(summary["checks"]["all_addon_glibc_available_and_matched"])
        self.assertTrue(
            summary["checks"]["all_mallinfo2_snapshots_valid_nonnegative"]
        )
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
                trim.SAMPLE_LABELS,
            )
            self.assertTrue(trial["identity"]["addon_glibc_available_both"])
            self.assertTrue(
                trial["identity"]["addon_glibc_version_matches_host_both"]
            )
            if trial["arm"] == "no_action":
                self.assertFalse(trial["trigger"]["trigger_file_written"])
                self.assertEqual(
                    trial["app_gc_invoked_counts_by_label"]["after_26"], 0
                )
                self.assertEqual(
                    trial["app_trim_invoked_counts_by_label"]["after_26"], 0
                )
                self.assertEqual(
                    trial["final_status"]["app"]["trim_invoked_count"], 0
                )
            elif trial["arm"] == "trim_only":
                self.assertTrue(trial["trigger"]["trigger_file_written"])
                self.assertEqual(trial["trigger"]["gc_invoked_count"], 0)
                self.assertEqual(trial["trigger"]["trim_invoked_count"], 1)
                self.assertIsInstance(trial["trigger"]["trim_return_code"], int)
                self.assertGreaterEqual(trial["trigger"]["trim_return_code"], 0)
                self.assertEqual(
                    trial["app_gc_invoked_counts_by_label"]["after_action"], 0
                )
                self.assertEqual(
                    trial["app_trim_invoked_counts_by_label"]["after_action"], 1
                )
                self.assertEqual(
                    trial["final_status"]["app"]["trim_invoked_count"], 1
                )
            else:
                self.assertTrue(trial["trigger"]["trigger_file_written"])
                self.assertEqual(trial["trigger"]["gc_invoked_count"], 1)
                self.assertEqual(trial["trigger"]["trim_invoked_count"], 1)
                self.assertIsInstance(trial["trigger"]["trim_return_code"], int)
                self.assertGreaterEqual(trial["trigger"]["trim_return_code"], 0)
                self.assertEqual(
                    trial["app_gc_invoked_counts_by_label"]["after_action"], 1
                )
                self.assertEqual(
                    trial["final_status"]["app"]["gc_invoked_count"], 1
                )
            self.assertEqual(
                trial["final_status"]["parent"]["gc_invoked_count"], 0
            )
            self.assertEqual(
                trial["final_status"]["parent"]["trim_invoked_count"], 0
            )
            self.assertTrue(trial["workspace"]["disposable_cleaned"])
        for trial_path in sorted((RESULTS / "trim_trials").glob("*.json")):
            self.assert_sanitized(trial_path)
            report = read_json(trial_path)
            self.assertTrue(report["completed"], report.get("failure"))
            self.assertEqual(len(report["rows"]), 26)
            self.assertEqual(len(report["samples"]), 6)
            for sample in report["samples"]:
                for side in ("app", "parent"):
                    for field in MALLINFO_KEYS:
                        self.assertGreaterEqual(
                            sample[side]["js"]["mallinfo2"][field], 0
                        )


if __name__ == "__main__":
    unittest.main(verbosity=2)
