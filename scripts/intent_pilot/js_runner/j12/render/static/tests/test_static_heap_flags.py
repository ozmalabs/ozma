#!/usr/bin/env python3
"""Offline unit tests for the separate static/ heap-flags comparison.

No Copilot process is spawned, no network is used, and no output file is
written.  Tests cover exact flag parsing, re-exec guard, explicit output path
guards, parent-tree preservation helper and loader/app-child flag
verification logic.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

STATIC = Path(__file__).resolve().parent.parent
if str(STATIC) not in sys.path:
    sys.path.insert(0, str(STATIC))

import static_heap_flags_compare as sc  # noqa: E402


def observation(
    label: str,
    *,
    loader_flags=None,
    child_flags=None,
    loader_adjacent=None,
    child_adjacent=None,
    child_identified=True,
    child_direct=True,
    child_index=True,
    loader_exe=True,
    child_exe=True,
    loader_libnode=True,
    child_libnode=True,
):
    loader_flags = loader_flags or {flag: 0 for flag in sc.STATIC_FLAGS}
    child_flags = child_flags or {flag: 0 for flag in sc.STATIC_FLAGS}
    loader_both = all(loader_flags.get(f, 0) == 1 for f in sc.STATIC_FLAGS)
    child_both = all(child_flags.get(f, 0) == 1 for f in sc.STATIC_FLAGS)
    if loader_adjacent is None:
        loader_adjacent = loader_both
    if child_adjacent is None:
        child_adjacent = child_both
    return {
        "label": label,
        "process_count": 2,
        "loader_identified": True,
        "app_child_identified": child_identified,
        "app_child_is_direct_loader_child": child_direct,
        "app_child_entry_index_js": child_index,
        "loader": {
            "exe_matches_engine": loader_exe,
            "libnode_mapped": loader_libnode,
            "has_index_js_entry": False,
            "has_npm_loader_entry": True,
            "static_flag_counts": loader_flags,
            "exact_flag_pair_adjacent_in_order": loader_adjacent,
        },
        "app_child": {
            "exe_matches_engine": child_exe,
            "libnode_mapped": child_libnode,
            "has_index_js_entry": child_index,
            "has_npm_loader_entry": False,
            "static_flag_counts": child_flags,
            "exact_flag_pair_adjacent_in_order": child_adjacent,
        },
    }


class TestFlagsAndReexecGuard(unittest.TestCase):
    def test_exact_static_flag_pair_and_arms(self):
        self.assertEqual(
            sc.STATIC_FLAGS,
            ("--heap-growing-percent=50", "--max-semi-space-size=8"),
        )
        self.assertEqual(sc.ARM_FLAGS["default"], ())
        self.assertEqual(sc.ARM_FLAGS["static_heap_flags"], sc.STATIC_FLAGS)

    def test_static_flags_summary_requires_exact_adjacent_single_pair(self):
        good = ["ozma-js", *sc.STATIC_FLAGS, "npm-loader.js", "--model", "x"]
        counts, adjacent = sc.static_flags_summary(good)
        self.assertEqual(counts, {flag: 1 for flag in sc.STATIC_FLAGS})
        self.assertTrue(adjacent)
        wrong_order = ["ozma-js", sc.STATIC_FLAGS[1], sc.STATIC_FLAGS[0], "x"]
        self.assertFalse(sc.static_flags_summary(wrong_order)[1])
        missing = ["ozma-js", sc.STATIC_FLAGS[0], "x"]
        counts, adjacent = sc.static_flags_summary(missing)
        self.assertEqual(counts[sc.STATIC_FLAGS[0]], 1)
        self.assertEqual(counts[sc.STATIC_FLAGS[1]], 0)
        self.assertFalse(adjacent)
        duplicate = ["ozma-js", *sc.STATIC_FLAGS, *sc.STATIC_FLAGS, "x"]
        counts, adjacent = sc.static_flags_summary(duplicate)
        self.assertEqual(counts[sc.STATIC_FLAGS[0]], 2)
        self.assertFalse(adjacent)
        near_miss = [
            "ozma-js",
            "--heap-growing-percent=50",
            "--max-semi-space-size=4",
            "x",
        ]
        counts, adjacent = sc.static_flags_summary(near_miss)
        self.assertEqual(counts["--max-semi-space-size=8"], 0)
        self.assertFalse(adjacent)

    def test_reexec_command_targets_this_static_script_only(self):
        cmd = sc.reexec_command(
            ["--output", "results/example.json", "--pyte-path", "PYTE"],
            Path(__file__).resolve().parent.parent
            / "static_heap_flags_compare.py",
        )
        self.assertEqual(cmd[0], sc.rc.UNSHARE)
        self.assertEqual(cmd[1:3], ["-Urn", sys.executable])
        self.assertIn("static_heap_flags_compare.py", cmd[3])
        self.assertNotIn("render_compare.py", cmd[3])
        self.assertIn("--in-netns", cmd)
        self.assertEqual(cmd[-1], "--in-netns")
        self.assertEqual(cmd[4:8], ["--output", "results/example.json", "--pyte-path", "PYTE"])
        self.assertEqual(sc.REEXEC_GUARD_ENV, "OZMA_J12_RENDER_STATIC_REEXEC_GUARD")


class TestOutputGuardsAndPreservation(unittest.TestCase):
    def test_output_path_must_be_explicit_inside_static_and_new(self):
        new_inside = sc.HERE / "results" / "nonexistent-unit-test-output.json"
        self.assertFalse(new_inside.exists())
        resolved = sc.validate_output_path(new_inside)
        self.assertEqual(resolved, new_inside.resolve())
        self.assertFalse(new_inside.exists())

        outside = sc.PARENT / "results" / "render_comparison.json"
        with self.assertRaises(ValueError):
            sc.validate_output_path(outside)

        existing_inside = sc.HERE / "tests" / "test_static_heap_flags.py"
        self.assertTrue(existing_inside.is_file())
        with self.assertRaises(ValueError):
            sc.validate_output_path(existing_inside, overwrite=False)
        self.assertEqual(
            sc.validate_output_path(existing_inside, overwrite=True),
            existing_inside.resolve(),
        )

    def test_parent_tree_snapshot_is_read_only_and_excludes_static(self):
        before = sc.snapshot_parent_tree()
        after = sc.snapshot_parent_tree()
        self.assertEqual(before, after)
        self.assertIsInstance(before[0], str)
        self.assertEqual(len(before[0]), 64)
        self.assertGreaterEqual(before[1], 1)
        # Static files must not contribute to the parent digest.
        static_file = sc.HERE / "static_heap_flags_compare.py"
        self.assertTrue(static_file.is_relative_to(sc.HERE.resolve()))
        parent_existing = sc.PARENT / "render_compare.py"
        self.assertTrue(parent_existing.is_file())
        self.assertFalse(parent_existing.is_relative_to(sc.HERE.resolve()))


class TestProcessFlagVerification(unittest.TestCase):
    def _full_flags(self):
        return {flag: 1 for flag in sc.STATIC_FLAGS}

    def test_default_control_passes_when_flags_absent_in_both_processes(self):
        observations = [
            observation("startup_trust_prompt"),
            observation("turn_00_settled"),
            observation("resize_after_turn_02"),
            observation("turn_05_settled"),
        ]
        summary = sc.summarize_process_observations(
            observations, expect_flags_present=False
        )
        self.assertTrue(summary["flag_verification_pass"])
        self.assertTrue(
            summary["static_flags_absent_from_loader_and_child_all_observations"]
        )
        self.assertTrue(summary["loader_and_app_child_identified_all_observations"])
        self.assertFalse(
            summary["loader_both_exact_flags_present_all_observations"]
        )
        self.assertEqual(len(summary["observations"]), 4)

    def test_static_arm_passes_when_both_exact_flags_in_loader_and_child_all_obs(self):
        observations = [
            observation(
                label,
                loader_flags=self._full_flags(),
                child_flags=self._full_flags(),
            )
            for label in (
                "startup_trust_prompt",
                "turn_00_settled",
                "resize_after_turn_02",
                "turn_05_settled",
            )
        ]
        summary = sc.summarize_process_observations(
            observations, expect_flags_present=True
        )
        self.assertTrue(summary["flag_verification_pass"])
        self.assertTrue(
            summary["loader_both_exact_flags_present_all_observations"]
        )
        self.assertTrue(
            summary["app_child_both_exact_flags_present_all_observations"]
        )
        self.assertTrue(
            summary["loader_and_app_child_identified_all_observations"]
        )
        for item in summary["observations"]:
            self.assertEqual(
                item["loader_static_flag_counts"], self._full_flags()
            )
            self.assertEqual(
                item["app_child_static_flag_counts"], self._full_flags()
            )
            self.assertTrue(item["loader_both_exact_flags_once"])
            self.assertTrue(item["app_child_both_exact_flags_once"])

    def test_static_arm_rejects_missing_flags_in_child_loader_or_wrong_order(self):
        full = self._full_flags()
        zero = {flag: 0 for flag in sc.STATIC_FLAGS}
        one_missing_child = {sc.STATIC_FLAGS[0]: 1, sc.STATIC_FLAGS[1]: 0}
        cases = {
            "missing_in_child": [
                observation("turn_00_settled", loader_flags=full, child_flags=one_missing_child)
            ],
            "missing_in_loader": [
                observation("turn_00_settled", loader_flags=one_missing_child, child_flags=full)
            ],
            "absent_both": [observation("turn_00_settled", loader_flags=zero, child_flags=zero)],
            "wrong_child_order": [
                observation(
                    "turn_00_settled",
                    loader_flags=full,
                    child_flags=full,
                    loader_adjacent=True,
                    child_adjacent=False,
                )
            ],
            "no_child_identified": [
                observation(
                    "turn_00_settled",
                    loader_flags=full,
                    child_flags=full,
                    child_identified=False,
                )
            ],
            "child_not_direct": [
                observation(
                    "turn_00_settled",
                    loader_flags=full,
                    child_flags=full,
                    child_direct=False,
                )
            ],
            "child_not_index_entry": [
                observation(
                    "turn_00_settled",
                    loader_flags=full,
                    child_flags=full,
                    child_index=False,
                )
            ],
            "exe_mismatch": [
                observation(
                    "turn_00_settled",
                    loader_flags=full,
                    child_flags=full,
                    child_exe=False,
                )
            ],
        }
        for name, observations in cases.items():
            with self.subTest(case=name):
                summary = sc.summarize_process_observations(
                    observations, expect_flags_present=True
                )
                self.assertFalse(
                    summary["flag_verification_pass"],
                    f"{name} unexpectedly passed",
                )

    def test_default_control_rejects_any_static_flag_present(self):
        full = self._full_flags()
        obs = [
            observation("turn_00_settled", loader_flags=full, child_flags={flag: 0 for flag in sc.STATIC_FLAGS})
        ]
        summary = sc.summarize_process_observations(
            obs, expect_flags_present=False
        )
        self.assertFalse(summary["flag_verification_pass"])
        self.assertFalse(
            summary["static_flags_absent_from_loader_and_child_all_observations"]
        )

    def test_no_observations_never_passes(self):
        for expect in (True, False):
            self.assertFalse(
                sc.summarize_process_observations([], expect_flags_present=expect)[
                    "flag_verification_pass"
                ]
            )


class TestPrivacyAndLabels(unittest.TestCase):
    def test_limitations_distinguish_scrollback_and_readonly_sources(self):
        joined = " ".join(sc.LIMITATIONS)
        self.assertIn("scrollback", joined.lower())
        self.assertIn("not a complete stable transcript", joined)
        self.assertIn("no real model inference", joined)
        self.assertIn("/proc/<pid>/cmdline", joined)
        self.assertIn("never command lines or paths", joined)

    def test_sanitize_strips_private_paths_and_internal_keys(self):
        private = "/" + "tmp/" + "j12-static-secret/output.json"
        report = {
            "path": private,
            "_internal": {"_display": ["raw transcript"]},
            "flags": list(sc.STATIC_FLAGS),
            "overall_pass": True,
        }
        clean = sc.rc.sanitize(report)
        blob = str(clean)
        self.assertNotIn("/" + "tmp/", blob)
        self.assertNotIn("raw transcript", blob)
        self.assertNotIn("_internal", blob)
        self.assertEqual(clean["flags"], list(sc.STATIC_FLAGS))


if __name__ == "__main__":
    unittest.main()
