#!/usr/bin/env python3
"""Tests for the J12 matched fenced-vs-plain ablation (j12/ablation only)."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ABLATION = HERE.parent
sys.path.insert(0, str(ABLATION))
import run_ablation as ab  # noqa: E402

RESULTS = ABLATION / "results"
SENSITIVE_PATTERNS = (r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME=")
RAW_CONTENT_MARKERS = ("const record_", "const long_", 'name:"sample"')


def read_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


class GeneratorTests(unittest.TestCase):
    def test_fenced_and_plain_same_bytes_and_lines(self):
        for turn in (0, 24):
            fenced = ab.make_reply("fenced_ts", turn, 1000)
            plain = ab.make_reply("plain_spaces", turn, 1000)
            self.assertTrue(fenced.startswith("```ts\n"))
            self.assertTrue(fenced.endswith(f"ENDREPLY{turn:04d}"))
            self.assertEqual(plain, fenced.replace("`", " "))
            self.assertEqual(
                len(plain.encode("utf-8")), len(fenced.encode("utf-8"))
            )
            self.assertEqual(plain.count("\n"), fenced.count("\n"))
            self.assertEqual(plain.count("\n"), 1002)
            self.assertEqual(fenced.count("`"), 6)
            self.assertEqual(plain.count("`"), 0)
            for variant in ab.STANDARD_VARIANTS:
                reply = ab.make_reply(variant, turn, 1000)
                metrics = ab.reply_metrics(variant, turn, 1000, reply)
                self.assertEqual(metrics["reply_bytes"], 50056 if turn == 0 else 51056)
                self.assertEqual(metrics["newline_count"], 1002)
                self.assertEqual(metrics["text_line_count"], 1003)
                self.assertEqual(metrics["content_line_count"], 1000)
                self.assertTrue(metrics["marker_suffix_ok"])
                self.assertTrue(
                    ab.validate_pair_relation(variant, turn, 1000, reply)
                )

    def test_long_lines_equal_total_bytes_and_pair_lines(self):
        for turn in (0, 24):
            standard = ab.make_reply("fenced_ts", turn, 1000)
            long_fenced = ab.make_reply("long_fenced_ts", turn, 1000)
            long_plain = ab.make_reply("long_plain_spaces", turn, 1000)
            self.assertEqual(
                len(long_fenced.encode("utf-8")),
                len(standard.encode("utf-8")),
            )
            self.assertEqual(long_plain, long_fenced.replace("`", " "))
            self.assertEqual(long_plain.count("`"), 0)
            self.assertEqual(long_fenced.count("\n"), 102)
            self.assertEqual(long_plain.count("\n"), 102)
            metrics = ab.reply_metrics("long_fenced_ts", turn, 1000, long_fenced)
            self.assertEqual(metrics["content_line_count"], 100)
            self.assertTrue(metrics["max_line_length"] > 400)
            self.assertTrue(
                ab.validate_pair_relation("long_fenced_ts", turn, 1000, long_fenced)
            )
            self.assertTrue(
                ab.validate_pair_relation(
                    "long_plain_spaces", turn, 1000, long_plain
                )
            )

    def test_short_lines_also_safe_for_unit_smoke(self):
        fenced = ab.make_reply("fenced_ts", 0, 3)
        plain = ab.make_reply("plain_spaces", 0, 3)
        long_fenced = ab.make_reply("long_fenced_ts", 0, 3)
        self.assertEqual(len(fenced), len(plain))
        self.assertEqual(len(fenced), len(long_fenced))
        self.assertEqual(fenced.count("\n"), plain.count("\n"))
        self.assertTrue(long_fenced.endswith("ENDREPLY0000"))
        self.assertEqual(long_fenced.count("\n"), 3)


class ProbeTests(unittest.TestCase):
    def run_engine(self, root: Path, script: Path, env: dict, expose_gc=True):
        engine = ab.base.DEFAULT_ENGINE24.resolve(strict=True)
        argv = [str(engine)]
        if expose_gc:
            argv.append("--expose-gc")
        argv.extend(["--require", str(ab.PROBE), str(script)])
        return subprocess.run(
            argv,
            cwd=str(root),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=30,
            text=True,
        )

    def test_probe_inert_in_parent_and_opt_in_and_app_isolate(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-probe-test-", dir="/tmp/opencode"
        ) as tmp:
            root = Path(tmp)
            home = root / "home"
            home.mkdir()
            script = root / "index.js"
            script.write_text(
                "let garbage = [];\n"
                "for (let i = 0; i < 120000; i++) {\n"
                "  garbage.push({ i, pad: 'x'.repeat(32) });\n"
                "}\n"
                "garbage = null;\n",
                encoding="utf-8",
            )
            base_env = {
                "HOME": str(home),
                "TMPDIR": str(root),
                "PATH": "/usr/bin:/bin",
                "LANG": "C.UTF-8",
            }

            # No explicit opt-in: inert even in the app-shaped child.
            file_off = root / "off.json"
            proc = self.run_engine(
                root,
                script,
                {
                    **base_env,
                    "COPILOT_RUN_APP": "1",
                    "OZMA_J12_GC_FILE": str(file_off),
                },
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-1000:])
            self.assertFalse(file_off.exists())

            # Opt-in but loader/parent role (no COPILOT_RUN_APP): inert.
            file_parent = root / "parent.json"
            proc = self.run_engine(
                root,
                script,
                {
                    **base_env,
                    "OZMA_J12_GC_PROBE": "1",
                    "OZMA_J12_GC_FILE": str(file_parent),
                },
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-1000:])
            self.assertFalse(file_parent.exists())

            # Opt-in in the app-shaped child: exactly one payload, one GC.
            file_child = root / "child.json"
            proc = self.run_engine(
                root,
                script,
                {
                    **base_env,
                    "COPILOT_RUN_APP": "1",
                    "OZMA_J12_GC_PROBE": "1",
                    "OZMA_J12_GC_FILE": str(file_child),
                },
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-1000:])
            self.assertTrue(file_child.is_file())
            text = file_child.read_text(encoding="utf-8")
            self.assertEqual(len(text.splitlines()), 1)
            self.assertNotIn(str(root), text)
            raw = json.loads(text)
            sanitized = ab.sanitize_probe(raw)
            self.assertTrue(sanitized["app_isolate"])
            self.assertTrue(sanitized["main_thread"])
            self.assertEqual(sanitized["script_basename"], "index.js")
            self.assertEqual(sanitized["exec_basename"], "ozma-js")
            self.assertEqual(sanitized["gc_method"], "global.gc")
            self.assertEqual(sanitized["gc_invoked_count"], 1)
            self.assertIsNone(sanitized["gc_error"])
            self.assertGreaterEqual(
                sanitized["pre_gc_used_heap_bytes"],
                sanitized["retained_used_heap_bytes"],
            )
            self.assertEqual(
                sanitized["reclaimed_used_heap_bytes"],
                sanitized["pre_gc_used_heap_bytes"]
                - sanitized["retained_used_heap_bytes"],
            )
            self.assertEqual(os.stat(file_child).st_mode & 0o777, 0o600)


class ContextTests(unittest.TestCase):
    def test_package_and_engine_fingerprints(self):
        package = ab.package_fingerprint()
        self.assertEqual(package["version"], "1.0.63")
        self.assertEqual(package["loader_sha256"], ab.base.EXPECTED_LOADER_SHA256)
        self.assertEqual(package["index_sha256"], ab.base.EXPECTED_INDEX_SHA256)
        self.assertEqual(package["app_sha256"], ab.base.EXPECTED_APP_SHA256)
        self.assertEqual(package["file_count"], 316)
        engine = ab.engine_fingerprint()
        self.assertEqual(engine["runtime_version"], "v24.22.1")


class SmokeIntegrationTests(unittest.TestCase):
    def test_small_smoke_all_four_variants(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-ablation-test-", dir="/tmp/opencode"
        ) as tmp:
            proc = subprocess.run(
                [
                    sys.executable,
                    str(ABLATION / "run_ablation.py"),
                    "--smoke",
                    "--turns",
                    "1",
                    "--lines",
                    "3",
                    "--settle",
                    "0",
                    "--arm-limit",
                    "60",
                    "--results-dir",
                    tmp,
                ],
                capture_output=True,
                text=True,
                timeout=240,
                env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            summary = read_json(Path(tmp) / "smoke_summary.json")
            self.assertTrue(summary["all_checks_ok"])
            self.assertTrue(summary["forbidden_pattern_scan"]["clean"])
            self.assertEqual(len(summary["trial_summaries"]), 4)
            self.assertTrue(summary["checks"]["all_trials_completed"])
            self.assertTrue(summary["checks"]["all_probes_valid"])
            self.assertTrue(summary["checks"]["all_gc_only_after_last_turn"])
            self.assertTrue(summary["checks"]["all_gc_probe_app_isolate"])
            self.assertTrue(summary["checks"]["all_clean_exit"])
            self.assertTrue(summary["checks"]["all_network_isolated"])
            self.assertTrue(summary["checks"]["all_workspace_clean"])
            self.assertEqual(
                summary["checks"]["standard_response_newline_count"], 5
            )
            self.assertEqual(summary["checks"]["long_response_newline_count"], 3)
            self.assertTrue(
                summary["checks"][
                    "primary_pair_newline_counts_equal"
                ]
            )
            self.assertTrue(
                summary["checks"]["long_pair_newline_counts_equal"]
            )
            for trial in summary["trial_summaries"]:
                probe = trial["diagnostic_gc"]
                self.assertTrue(probe["app_isolate"])
                self.assertEqual(probe["gc_invoked_count"], 1)
                self.assertTrue(
                    trial["diagnostic_gc_probe"]["file_absent_during_turns"]
                )
                self.assertTrue(trial["workspace"]["disposable_cleaned"])
            serialized = json.dumps(summary, sort_keys=True)
            for pattern in SENSITIVE_PATTERNS:
                self.assertIsNone(re.search(pattern, serialized))
            for marker in RAW_CONTENT_MARKERS:
                self.assertNotIn(marker, serialized)


class StoredResultsTests(unittest.TestCase):
    def assert_sanitized(self, path: Path) -> None:
        self.assertLess(path.stat().st_size, 512 * 1024, path.name)
        text = path.read_text(encoding="utf-8")
        for pattern in SENSITIVE_PATTERNS:
            self.assertIsNone(re.search(pattern, text), f"{path.name}: {pattern}")
        for marker in RAW_CONTENT_MARKERS:
            self.assertNotIn(marker, text, path.name)

    def test_stored_smoke_if_present(self):
        path = RESULTS / "smoke_summary.json"
        if not path.exists():
            self.skipTest("stored smoke summary not generated")
        self.assert_sanitized(path)
        summary = read_json(path)
        self.assertTrue(summary["all_checks_ok"])
        self.assertEqual(summary["mode"], "smoke")
        for trial_path in sorted((RESULTS / "smoke_trials").glob("*.json")):
            self.assert_sanitized(trial_path)

    def test_stored_full_ablation_if_present(self):
        path = RESULTS / "ablation_summary.json"
        if not path.exists():
            self.skipTest("stored full ablation summary not generated")
        self.assert_sanitized(path)
        summary = read_json(path)
        self.assertTrue(summary["all_checks_ok"], summary["checks"])
        self.assertEqual(summary["mode"], "full")
        self.assertEqual(summary["design"]["turns"], 25)
        self.assertEqual(summary["design"]["lines_per_response"], 1000)
        self.assertEqual(
            [(item["variant"], item["pass"]) for item in summary["design"]["sequence"]],
            ab.FULL_SEQUENCE,
        )
        self.assertEqual(len(summary["trial_summaries"]), 8)
        self.assertTrue(summary["checks"]["all_trials_completed"])
        self.assertTrue(summary["checks"]["all_markers_verified"])
        self.assertTrue(summary["checks"]["all_response_lengths_verified"])
        self.assertTrue(
            summary["checks"]["all_plain_fence_relations_verified"]
        )
        self.assertTrue(
            summary["checks"][
                "all_response_bytes_equal_per_turn_across_arms_and_repeats"
            ]
        )
        self.assertEqual(
            summary["checks"]["standard_response_newline_count"], 1002
        )
        self.assertEqual(summary["checks"]["long_response_newline_count"], 102)
        self.assertTrue(summary["checks"]["all_gc_only_after_last_turn"])
        self.assertTrue(summary["checks"]["all_gc_probe_app_isolate"])
        self.assertTrue(summary["checks"]["package_and_engine_unchanged"])
        self.assertFalse(summary["claim_of_benefit"])
        belief = summary["comparisons"]["primary_fenced_vs_plain"]
        self.assertEqual(len(belief["passes"]), 2)
        for key in (
            "sampled_peak_pss_kib_delta",
            "last_turn_pss_kib_delta",
            "timed_workload_elapsed_s_delta",
            "pre_gc_used_heap_bytes_delta",
            "retained_used_heap_bytes_delta",
        ):
            self.assertIn(key, belief["passes"][0])
        for trial_path in sorted((RESULTS / "trials").glob("*.json")):
            self.assert_sanitized(trial_path)
            trial = read_json(trial_path)
            self.assertEqual(trial["turns_requested"], 25)
            self.assertTrue(trial["completed"], trial.get("failure"))
            self.assertEqual(trial["observed_output_markers"], 25)
            self.assertEqual(trial["provider_request_count"], 25)
            self.assertEqual(trial["server_response_count"], 25)
            self.assertTrue(trial["diagnostic_gc_probe"]["file_absent_during_turns"])
            self.assertFalse(trial["diagnostic_gc_probe"]["gc_seen_during_turns"])
            self.assertEqual(trial["diagnostic_gc"]["gc_invoked_count"], 1)
            self.assertTrue(trial["diagnostic_gc"]["app_isolate"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
