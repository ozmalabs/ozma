#!/usr/bin/python3
"""Unit tests for the W6 matched diagnostic compactor (no live runs)."""

from __future__ import annotations

import copy
import json
import math
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import compact  # noqa: E402


BASE_CONFIG = {
    "arm_seconds": 5.0,
    "background_tabs": 7,
    "backgrounds_digest": "sha256:" + "9" * 64,
    "dataset": "synthetic",
    "diagnostic": True,
    "full_arm_seconds": 1800.0,
    "network_schedule": "synthetic",
    "oracle": "synthetic",
    "pressure_at_ratio": 0.5,
    "pressure_every_seconds": None,
    "pressure_hold_seconds": None,
    "pressure_sequence": "midpoint",
    "profile_seed": 1,
    "sample_interval": 1.0,
    "switches_per_task": 2,
    "task_interval": 1.5,
    "view_startup_grace": 0.15,
    "view_timeout": 8.0,
    "viewport": {"width": 1280, "height": 800},
}
BUILD_META = {
    "platform": "Linux-test",
    "system": "Linux",
    "machine": "x86_64",
    "python": "3.12-test",
    "playwright": "1.0",
    "psutil": "5.9",
    "cpu_model": "synthetic-cpu",
    "host_memory_mib": 8192,
    "display": "synthetic",
    "chromium": {
        "exists": True,
        "size_bytes": 123,
        "sha256": "a" * 64,
        "version_expected": "synthetic-chromium",
    },
    "view": {"exists": True, "size_bytes": 456, "sha256": "b" * 64},
    "fixture": {"sha256": "c" * 64},
    "index": {"sha256": "d" * 64},
    "verify": {"sha256": "e" * 64},
}
CONFIG_DIGEST = "sha256:" + "f" * 64


def expected_tasks(scenario: str) -> list[dict]:
    implementation, sequence, lifecycle = scenario.split(":")
    tasks = []
    for index in range(1, 7):
        block = f"aa-{index:02d}"
        for slot, suffix in enumerate(("first", "second")):
            tasks.append(
                {
                    "scenario": scenario,
                    "implementation": implementation,
                    "sequence": sequence,
                    "lifecycle": lifecycle,
                    "block_kind": "aa",
                    "block_index": index,
                    "block_name": block,
                    "order": ["A", "A"],
                    "slot": slot,
                    "arm": "A",
                    "label": f"{block}-{suffix}-A",
                }
            )
    for index in range(1, 7):
        block = f"abc-{index:02d}"
        order = list(compact.PERMUTATIONS[(index - 1) % len(compact.PERMUTATIONS)])
        for slot, arm in enumerate(order):
            tasks.append(
                {
                    "scenario": scenario,
                    "implementation": implementation,
                    "sequence": sequence,
                    "lifecycle": lifecycle,
                    "block_kind": "abc",
                    "block_index": index,
                    "block_name": block,
                    "order": order,
                    "slot": slot,
                    "arm": arm,
                    "label": f"{block}-slot{slot + 1}-{arm}",
                }
            )
    return tasks


def checkpoint_rel(task: dict) -> Path:
    return (
        Path("arms")
        / task["scenario"].replace(":", "-")
        / f"{task['block_name']}-slot{task['slot'] + 1}-{task['arm']}.json"
    )


def make_samples(
    pss: float,
    *,
    times: list[float] | None = None,
    complete: list[bool] | None = None,
) -> list[dict]:
    if times is None:
        times = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 5.2]
    if complete is None:
        complete = [True] * len(times)
    samples = []
    for index, elapsed in enumerate(times):
        samples.append(
            {
                "complete": complete[index],
                "cpu_seconds": round(index * 0.1, 3),
                "elapsed_seconds": elapsed,
                "energy_delta_j": None,
                "energy_reason": "synthetic unreadable",
                "energy_status": "unknown",
                "energy_total_j": None,
                "label": "steady",
                "memory_available_mib": 24000.0 - index,
                "memory_total_mib": 32000.0,
                "missing_processes": [],
                "pid_error": None,
                "processes": 16,
                "pss_mib": pss,
                "renderer_processes": 10,
                "sample_overhead_ms": 1.0,
                "swap_pss_mib": 0.0,
                "swap_used_mib": 128.0,
                "vanished": 0,
                "vmstat": {
                    "pgmajfault": 100 + index,
                    "pswpin": 10 + index,
                    "pswpout": 5 + index,
                },
                "wall_time": f"2026-01-01T00:00:{index:02d}+00:00",
            }
        )
    return samples


def make_arm(
    task: dict,
    *,
    pss: float = 200.0,
    completion_ms: float = 400.0,
    switch_ms: float = 30.0,
    samples: list[dict] | None = None,
    ok: bool = True,
    config_digest: str = CONFIG_DIGEST,
    config_overrides: dict | None = None,
) -> dict:
    arm_config = dict(BASE_CONFIG)
    if config_overrides:
        arm_config.update(config_overrides)
    if samples is None:
        samples = make_samples(pss)
    attempts = []
    for attempt_index in range(2):
        handoff = (
            {"action": "handoff", "ok": True}
            if task["arm"] in ("B", "C")
            else None
        )
        switches = [
            {
                "action": "a",
                "input_to_correct_view_ms": switch_ms,
                "ok": True,
            },
            {
                "action": "b",
                "input_to_correct_view_ms": switch_ms,
                "ok": True,
            },
        ]
        attempts.append(
            {
                "attempt": attempt_index,
                "ok": ok,
                "errors": [] if ok else ["SyntheticError: failed"],
                "handoff": handoff,
                "handoff_ms": 5.0 if handoff else None,
                "handoff_open_ms": 0.0,
                "actions": [
                    {
                        "kind": "open",
                        "action": "open",
                        "ok": True,
                        "input_to_correct_view_ms": None,
                    }
                ],
                "switches": switches,
                "task_completion_ms": completion_ms,
            }
        )
    summary = {
        "arm": task["arm"],
        "ok": ok,
        "diagnostic": True,
        "failures": [],
        "parity": {"passed": True, "failures": []},
        "b2": {
            "verified": True,
            "eligible_clean_only": True,
            "pressure_planned": 1,
            "pressure_applied": 1,
            "pressure_verified": True,
            "setup_release_required": False,
            "setup_release_ok": True,
            "violations": [],
        },
        "instrumentation": {
            "paint": {
                "status": "known" if task["arm"] == "A" else "unknown",
                "reason": None if task["arm"] == "A" else "no paint provider",
            },
            "site_script_execution": {"status": "executed"},
            "renderer_residency": {"status": "present"},
        },
        "metrics": {
            "energy": {
                "status": "unknown",
                "joules": None,
                "reason": "synthetic unreadable",
            },
            "swap_io": {"pswpin_delta": 1, "pswpout_delta": 1, "pgmajfault_delta": 2},
        },
    }
    return {
        "schema": compact.ARM_SCHEMA,
        "sanitized": True,
        "ok": ok,
        "started_at": "2026-01-01T00:00:00+00:00",
        "finished_at": "2026-01-01T00:00:06+00:00",
        "config_digest": config_digest,
        "task": task,
        "build": copy.deepcopy(BUILD_META),
        "config": arm_config,
        "summary": summary,
        "raw": {
            "attempts": attempts,
            "samples": samples,
            "action_samples": [],
        },
        "failures": [],
    }


def write_input(root: Path, arms: list[dict], *, config_overrides: dict | None = None) -> None:
    root.mkdir(parents=True, exist_ok=True)
    config = dict(BASE_CONFIG)
    config["_digest"] = CONFIG_DIGEST
    config["build"] = copy.deepcopy(BUILD_META)
    if config_overrides:
        config.update(config_overrides)
    (root / "config.json").write_text(
        json.dumps(config, indent=2) + "\n", encoding="utf-8"
    )
    for arm in arms:
        rel = checkpoint_rel(arm["task"])
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(arm, indent=2) + "\n", encoding="utf-8")


class ExistingResultsTests(unittest.TestCase):
    def test_abc_check_partial_compaction(self):
        source = HERE / "results" / "abc-check"
        raw_a = json.loads(
            (
                source
                / "arms"
                / "native-mixed-cold"
                / "abc-01-slot1-A.json"
            ).read_text(encoding="utf-8")
        )
        raw_b = json.loads(
            (
                source
                / "arms"
                / "native-mixed-cold"
                / "abc-01-slot2-B.json"
            ).read_text(encoding="utf-8")
        )
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "compact"
            self.assertEqual(compact.main([str(source), str(out)]), 0)
            summary = json.loads((out / "summary.json").read_text(encoding="utf-8"))
            self.assertEqual(summary["schema"], compact.SCHEMA)
            self.assertFalse(summary["claims"]["enabled"])
            self.assertEqual(summary["input"]["arms_loaded"], 3)
            self.assertEqual(summary["schedule"]["present_expected_arms"], 3)
            self.assertFalse(summary["schedule"]["all_expected_present"])
            self.assertFalse(summary["schedule"]["schedules_verified"])
            scenario = summary["scenarios"]["native:mixed:cold"]
            self.assertEqual(scenario["schedule"]["present_arms"], 3)
            self.assertEqual(scenario["schedule"]["missing_arm_count"], 27)
            self.assertTrue(scenario["schedule"]["metadata_ok"])
            self.assertTrue(scenario["schedule"]["config_ok"])
            self.assertFalse(scenario["schedule"]["complete"])
            self.assertFalse(scenario["noise"]["complete"])
            self.assertEqual(scenario["noise"]["complete_pairs"], 0)
            self.assertEqual(scenario["paired"]["complete_blocks"], 1)
            block = scenario["paired"]["blocks"][0]
            self.assertTrue(block["complete"])
            self.assertEqual(block["order"], ["A", "B", "C"])
            self.assertEqual(block["paired"]["B"]["status"], "ok")
            self.assertEqual(block["paired"]["C"]["status"], "ok")
            # Descriptive A-B integrated PSS delta matches raw summary values.
            expected_delta = (
                raw_a["summary"]["metrics"]["integrated_pss_mib_seconds"]
                - raw_b["summary"]["metrics"]["integrated_pss_mib_seconds"]
            )
            self.assertAlmostEqual(
                block["paired"]["B"]["delta_A_minus_role"][
                    "integrated_pss_mib_seconds"
                ],
                round(expected_delta, 3),
                places=3,
            )
            arm_a = summary["arms"]["native:mixed:cold/abc-01-slot1-A"]
            self.assertAlmostEqual(
                arm_a["metrics"]["integrated_pss_mib_seconds"],
                raw_a["summary"]["metrics"]["integrated_pss_mib_seconds"],
                places=3,
            )
            self.assertAlmostEqual(
                arm_a["metrics"]["steady_median_pss_mib"],
                raw_a["summary"]["metrics"]["median_pss_mib"],
                places=3,
            )
            self.assertAlmostEqual(
                arm_a["latency"]["channel_switch"]["p95_ms"],
                raw_a["summary"]["latency"]["channel_switch"]["p95_ms"],
                places=3,
            )
            self.assertAlmostEqual(
                arm_a["latency"]["completion"]["median_ms"],
                raw_a["summary"]["latency"]["completion"]["median_ms"],
                places=3,
            )
            fixed = arm_a["metrics"]["fixed_5s_integrated_pss_mib_seconds"]
            self.assertEqual(arm_a["metrics"]["fixed_5s_status"], "ok")
            self.assertIsNotNone(fixed)
            self.assertGreater(fixed, 0)
            self.assertLess(
                fixed, arm_a["metrics"]["integrated_pss_mib_seconds"]
            )
            # Coverage is present for all expected arms, missing placeholders included.
            coverage = summary["coverage_all_arms"]["native:mixed:cold"]
            self.assertEqual(len(coverage), 30)
            present = [v for v in coverage.values() if v["status"] == "present"]
            self.assertEqual(len(present), 3)
            self.assertEqual(
                sum(v["status"] == "missing" for v in coverage.values()), 27
            )
            # Compact samples and arm files are written and sanitized/compact.
            for label, filename in (
                ("abc-01-slot1-A", "abc-01-slot1-A.json"),
                ("abc-01-slot2-B", "abc-01-slot2-B.json"),
                ("abc-01-slot3-C", "abc-01-slot3-C.json"),
            ):
                arm_path = out / "arms" / "native-mixed-cold" / filename
                sample_path = out / "samples" / "native-mixed-cold" / filename
                self.assertTrue(arm_path.is_file())
                self.assertTrue(sample_path.is_file())
                arm_record = json.loads(arm_path.read_text(encoding="utf-8"))
                self.assertEqual(arm_record["label"], label)
                self.assertIn("build_hashes", arm_record)
                sample_payload = json.loads(sample_path.read_text(encoding="utf-8"))
                self.assertEqual(len(sample_payload["samples"]), 7)
                required = {
                    "elapsed_seconds",
                    "wall_time",
                    "pss_mib",
                    "processes",
                    "renderer_processes",
                    "memory_available_mib",
                    "swap_used_mib",
                    "complete",
                }
                self.assertTrue(
                    required.issubset(sample_payload["samples"][0].keys())
                )
                self.assertNotIn("attempts", sample_payload)
            markdown = (out / "summary.md").read_text(encoding="utf-8")
            self.assertIn("No claims", markdown)
            self.assertIn("Limitations", markdown)
            self.assertIn("native:mixed:cold", markdown)

    def test_diagnostic_partial_aa_noise(self):
        source = HERE / "results" / "diagnostic"
        raw_integrated = {}
        for path in sorted((source / "arms" / "native-mixed-cold").glob("*.json")):
            data = json.loads(path.read_text(encoding="utf-8"))
            raw_integrated[data["task"]["label"]] = data["summary"]["metrics"][
                "integrated_pss_mib_seconds"
            ]
        expected_noise = max(
            abs(
                raw_integrated[f"aa-{index:02d}-second-A"]
                - raw_integrated[f"aa-{index:02d}-first-A"]
            )
            for index in range(1, 7)
        )
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "compact"
            self.assertEqual(compact.main([str(source), str(out)]), 0)
            summary = json.loads((out / "summary.json").read_text(encoding="utf-8"))
            self.assertEqual(summary["input"]["arms_loaded"], 12)
            self.assertEqual(summary["schedule"]["present_expected_arms"], 12)
            self.assertFalse(summary["schedule"]["all_expected_present"])
            scenario = summary["scenarios"]["native:mixed:cold"]
            self.assertEqual(scenario["schedule"]["present_arms"], 12)
            self.assertEqual(scenario["schedule"]["missing_arm_count"], 18)
            self.assertTrue(scenario["schedule"]["metadata_ok"])
            self.assertFalse(scenario["schedule"]["complete"])
            noise = scenario["noise"]
            self.assertTrue(noise["complete"])
            self.assertEqual(noise["complete_pairs"], 6)
            self.assertAlmostEqual(
                noise["max_abs_delta"]["integrated_pss_mib_seconds"],
                round(expected_noise, 3),
                places=3,
            )
            self.assertIsNotNone(
                noise["max_abs_delta"]["fixed_5s_integrated_pss_mib_seconds"]
            )
            self.assertIsNotNone(noise["max_abs_delta"]["steady_median_pss_mib"])
            self.assertIsNotNone(noise["max_abs_delta"]["channel_switch_p95_ms"])
            self.assertIsNotNone(noise["max_abs_delta"]["completion_median_ms"])
            # No ABC blocks are present in this partial run.
            self.assertEqual(scenario["paired"]["complete_blocks"], 0)
            self.assertTrue(
                all(
                    block["paired"]["B"]["status"] == "missing_arm"
                    for block in scenario["paired"]["blocks"]
                )
            )
            # Other scenarios are reported missing rather than omitted.
            self.assertEqual(
                summary["coverage_all_arms"]["package:read-only:warm"]["aa-01-first-A"][
                    "status"
                ],
                "missing",
            )
            self.assertEqual(len(summary["coverage_all_arms"]), 8)
            self.assertEqual(
                sum(len(rows) for rows in summary["coverage_all_arms"].values()),
                240,
            )


class FixedWindowTests(unittest.TestCase):
    def test_linear_interpolation_to_five_seconds(self):
        samples = [
            {"elapsed_seconds": float(t), "pss_mib": 100.0, "complete": True}
            for t in range(5)
        ] + [
            {"elapsed_seconds": 5.2, "pss_mib": 110.0, "complete": True}
        ]
        result = compact.fixed_5s_integral(samples)
        self.assertEqual(result["status"], "ok")
        self.assertTrue(result["end_interpolated"])
        # 4 s at 100 plus linear 100 -> 108.333 over [4, 5].
        expected = 400.0 + (100.0 + (100.0 + 10.0 * (1.0 / 1.2))) / 2.0
        self.assertAlmostEqual(result["value_mib_seconds"], round(expected, 3), places=3)

    def test_exact_five_marks_not_interpolated(self):
        samples = [
            {"elapsed_seconds": float(t), "pss_mib": float(100 + t), "complete": True}
            for t in range(6)
        ]
        result = compact.fixed_5s_integral(samples)
        self.assertEqual(result["status"], "ok")
        self.assertFalse(result["end_interpolated"])
        # Trapezoid of 100..105 over 5 s = 512.5.
        self.assertEqual(result["value_mib_seconds"], 512.5)

    def test_missing_conditions(self):
        base = [
            {"elapsed_seconds": float(t), "pss_mib": 100.0, "complete": True}
            for t in range(6)
        ]
        self.assertEqual(
            compact.fixed_5s_integral(base[:5])["reason"],
            "coverage_ends_before_fixed_window",
        )
        gap = [base[0], base[1], base[3], base[5]]
        self.assertTrue(
            compact.fixed_5s_integral(gap)["reason"].startswith("gap_in_fixed_window")
        )
        incomplete = copy.deepcopy(base)
        incomplete[2]["complete"] = False
        self.assertEqual(
            compact.fixed_5s_integral(incomplete)["reason"],
            "incomplete_sample_in_fixed_window",
        )
        no_pss = copy.deepcopy(base)
        no_pss[3]["pss_mib"] = None
        self.assertEqual(
            compact.fixed_5s_integral(no_pss)["reason"],
            "missing_pss_in_fixed_window",
        )
        late = [
            {"elapsed_seconds": 0.4 + t, "pss_mib": 100.0, "complete": True}
            for t in range(6)
        ]
        self.assertEqual(
            compact.fixed_5s_integral(late)["reason"],
            "first_sample_after_window_start",
        )
        self.assertEqual(
            compact.fixed_5s_integral([])["reason"], "no_steady_samples"
        )


class SyntheticScheduleTests(unittest.TestCase):
    def test_complete_single_scenario_noise_and_pairing(self):
        scenario = "native:mixed:cold"
        tasks = expected_tasks(scenario)
        arms = []
        for task in tasks:
            if task["block_kind"] == "aa":
                delta = task["block_index"]
                if task["slot"] == 0:
                    arm = make_arm(
                        task,
                        pss=200.0,
                        completion_ms=400.0,
                        switch_ms=30.0,
                    )
                else:
                    arm = make_arm(
                        task,
                        pss=200.0 + delta,
                        completion_ms=400.0 + delta,
                        switch_ms=30.0 + delta,
                    )
            else:
                role = task["arm"]
                values = {
                    "A": (300.0, 500.0, 40.0),
                    "B": (280.0, 250.0, 15.0),
                    "C": (290.0, 300.0, 20.0),
                }[role]
                arm = make_arm(
                    task,
                    pss=values[0],
                    completion_ms=values[1],
                    switch_ms=values[2],
                )
            arms.append(arm)
        with tempfile.TemporaryDirectory() as tmp:
            inp = Path(tmp) / "in"
            out = Path(tmp) / "out"
            write_input(inp, arms)
            summary = compact.compact_directory(inp, out)
            self.assertEqual(summary["schedule"]["present_expected_arms"], 30)
            self.assertEqual(summary["schedule"]["expected_total_arms"], 240)
            self.assertFalse(summary["schedule"]["all_expected_present"])
            scenario_row = summary["scenarios"][scenario]
            self.assertTrue(scenario_row["schedule"]["complete"])
            self.assertTrue(scenario_row["schedule"]["metadata_ok"])
            self.assertTrue(scenario_row["schedule"]["config_ok"])
            self.assertTrue(scenario_row["schedule"]["verified"])
            noise = scenario_row["noise"]
            self.assertTrue(noise["complete"])
            self.assertEqual(noise["max_abs_delta"]["steady_median_pss_mib"], 6.0)
            self.assertEqual(
                noise["max_abs_delta"]["integrated_pss_mib_seconds"], 31.2
            )
            self.assertEqual(
                noise["max_abs_delta"]["fixed_5s_integrated_pss_mib_seconds"], 30.0
            )
            self.assertEqual(noise["max_abs_delta"]["channel_switch_p95_ms"], 6.0)
            self.assertEqual(noise["max_abs_delta"]["completion_median_ms"], 6.0)
            paired = scenario_row["paired"]
            self.assertTrue(paired["complete"])
            self.assertEqual(paired["complete_blocks"], 6)
            # ABC block 2 order is A,C,B.
            self.assertEqual(paired["blocks"][1]["order"], ["A", "C", "B"])
            for block in paired["blocks"]:
                self.assertEqual(block["paired"]["B"]["status"], "ok")
                self.assertEqual(block["paired"]["C"]["status"], "ok")
                self.assertEqual(
                    block["paired"]["B"]["delta_A_minus_role"][
                        "integrated_pss_mib_seconds"
                    ],
                    104.0,
                )
                self.assertEqual(
                    block["paired"]["B"]["delta_A_minus_role"][
                        "fixed_5s_integrated_pss_mib_seconds"
                    ],
                    100.0,
                )
                self.assertEqual(
                    block["paired"]["B"]["delta_A_minus_role"]["steady_median_pss_mib"],
                    20.0,
                )
                self.assertEqual(
                    block["paired"]["B"]["delta_A_minus_role"]["channel_switch_p95_ms"],
                    25.0,
                )
                self.assertEqual(
                    block["paired"]["B"]["delta_A_minus_role"]["completion_median_ms"],
                    250.0,
                )
                self.assertEqual(
                    block["paired"]["C"]["delta_A_minus_role"][
                        "integrated_pss_mib_seconds"
                    ],
                    52.0,
                )
                self.assertTrue(
                    block["paired"]["B"]["exceeds_noise_bound"][
                        "integrated_pss_mib_seconds"
                    ]
                )
            record_a = summary["arms"][f"{scenario}/abc-01-slot1-A"]
            self.assertEqual(record_a["metrics"]["integrated_pss_mib_seconds"], 1560.0)
            self.assertEqual(
                record_a["metrics"]["fixed_5s_integrated_pss_mib_seconds"], 1500.0
            )
            self.assertEqual(record_a["metrics"]["steady_median_pss_mib"], 300.0)
            self.assertEqual(record_a["latency"]["channel_switch"]["p95_ms"], 40.0)
            self.assertEqual(record_a["latency"]["completion"]["median_ms"], 500.0)
            self.assertEqual(record_a["coverage"]["attempts"], 2)
            self.assertEqual(record_a["coverage"]["handoffs"], 0)
            record_c = summary["arms"][f"{scenario}/abc-01-slot3-C"]
            self.assertEqual(record_c["coverage"]["handoffs"], 2)
            self.assertEqual(record_c["coverage"]["completed_l3_tasks"], 2)
            self.assertEqual(record_c["coverage"]["completed_l0_tasks"], 0)
            self.assertEqual(summary["build"]["hashes"]["chromium_sha256"], "a" * 64)
            self.assertEqual(
                summary["build"]["hashes"]["config_digest"], CONFIG_DIGEST
            )
            present_arms = sum(
                1
                for rows in summary["coverage_all_arms"].values()
                for entry in rows.values()
                if entry["status"] == "present"
            )
            self.assertEqual(present_arms, 30)
            self.assertTrue(
                (out / "arms" / "native-mixed-cold" / "aa-01-slot1-A.json").is_file()
            )
            self.assertTrue(
                (out / "samples" / "native-mixed-cold" / "aa-01-slot1-A.json").is_file()
            )
            markdown = (out / "summary.md").read_text(encoding="utf-8")
            self.assertIn("| native:mixed:cold | 30/30 | 6/6 | 6/6 |", markdown)

    def test_schedule_mismatch_unexpected_and_config_warning(self):
        scenario = "native:mixed:cold"
        tasks = expected_tasks(scenario)
        first = make_arm(tasks[0], pss=200.0)
        first["task"]["block_index"] = 99
        first["config"]["task_interval"] = 99.0
        second = make_arm(tasks[1], pss=201.0)
        extra_task = dict(tasks[0])
        extra_task["label"] = "aa-01-slot9-Z"
        extra_task["arm"] = "Z"
        extra = make_arm(extra_task, pss=200.0)
        with tempfile.TemporaryDirectory() as tmp:
            inp = Path(tmp) / "in"
            out = Path(tmp) / "out"
            write_input(inp, [first, second])
            extra_path = inp / "arms" / "native-mixed-cold" / "aa-01-slot9-Z.json"
            extra_path.write_text(json.dumps(extra), encoding="utf-8")
            summary = compact.compact_directory(inp, out)
            row = summary["scenarios"][scenario]["schedule"]
            detail = summary["schedule"]["scenarios"][scenario]
            self.assertFalse(row["complete"])
            self.assertFalse(row["metadata_ok"])
            self.assertFalse(row["config_ok"])
            self.assertFalse(row["verified"])
            # Present arms count only expected labels; extra is unexpected.
            self.assertEqual(row["present_arms"], 2)
            self.assertEqual(row["unexpected_labels"], ["aa-01-slot9-Z"])
            self.assertEqual(detail["unexpected_labels"], ["aa-01-slot9-Z"])
            mismatch_by_label = {
                item["label"]: item["fields"]
                for item in detail["metadata_mismatches"]
            }
            self.assertIn("aa-01-first-A", mismatch_by_label)
            self.assertIn("block_index", mismatch_by_label["aa-01-first-A"])
            config_by_label = {
                item["label"]: item["fields"]
                for item in detail["config_value_mismatches"]
            }
            self.assertIn("aa-01-first-A", config_by_label)
            self.assertIn("task_interval", config_by_label["aa-01-first-A"])
            self.assertTrue(
                any("unexpected_scenario_or_label" == item["reason"]
                    for item in summary["schedule"]["unexpected_files"])
            )
            self.assertTrue(any("config mismatch" in w for w in summary["warnings"]))
            # Unexpected arm still has a compact arm/sample output.
            self.assertTrue(
                (out / "arms" / "native-mixed-cold" / "aa-01-slot9-Z.json").is_file()
            )

    def test_sanitization_cli_and_nonfinite_values(self):
        scenario = "native:mixed:cold"
        task = expected_tasks(scenario)[0]
        arm = make_arm(task, pss=200.0)
        arm["raw"]["samples"][0]["wall_time"] = (
            "http://user:pass@127.0.0.1/x?token=abc&channel=a"
        )
        arm["raw"]["samples"][1]["sample_overhead_ms"] = float("nan")
        arm["failures"] = ["Bearer topsecret", "token=abc at http://u:p@h/"]
        with tempfile.TemporaryDirectory() as tmp:
            inp = Path(tmp) / "in"
            out = Path(tmp) / "out"
            write_input(inp, [arm])
            env = dict(os.environ)
            env["PYTHONDONTWRITEBYTECODE"] = "1"
            result = subprocess.run(
                [sys.executable, str(HERE / "compact.py"), str(inp), str(out)],
                capture_output=True,
                text=True,
                env=env,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("compacted 1 arms", result.stdout)
            combined = ""
            for path in out.rglob("*"):
                if path.is_file():
                    combined += path.read_text(encoding="utf-8")
            self.assertNotIn("topsecret", combined)
            self.assertNotIn("token=abc", combined)
            self.assertNotIn("user:pass", combined)
            self.assertNotIn("u:p@", combined)
            sample_payload = json.loads(
                (
                    out
                    / "samples"
                    / "native-mixed-cold"
                    / "aa-01-slot1-A.json"
                ).read_text(encoding="utf-8")
            )
            self.assertIn("[REDACTED]", sample_payload["samples"][0]["wall_time"])
            self.assertIsNone(sample_payload["samples"][1]["sample_overhead_ms"])
            # Strict JSON files parse without NaN tokens.
            for path in out.rglob("*.json"):
                text = path.read_text(encoding="utf-8")
                self.assertNotIn("NaN", text)
                json.loads(text)
            markdown = (out / "summary.md").read_text(encoding="utf-8")
            self.assertIn("No claims", markdown)
            self.assertIn("Limitations", markdown)


if __name__ == "__main__":
    unittest.main()
