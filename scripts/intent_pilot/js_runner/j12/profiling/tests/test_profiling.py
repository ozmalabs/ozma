#!/usr/bin/env python3
"""Tests for J12 profiling preload, sanitizer and generated sanitized report.

The test process re-executes itself inside a private user/network namespace
with only loopback, disposable temporary homes and no credentials. Fixture
workloads are synthetic; no upstream or sibling file is modified.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PROFILING = HERE.parent
sys.path.insert(0, str(PROFILING))

import run_profile as R  # noqa: E402

P = R.load_pty_engine24()
ENGINE = R.Path(P.DEFAULT_ENGINE24).resolve(strict=True)
PRELOAD = R.PRELOAD
FIXTURE = HERE / "fixtures" / "workload_app.js"
REPORT = PROFILING / "results" / "j12_profiling_report.json"
EXPECTED_ENGINE_VERSION = P.EXPECTED_ENGINE_VERSION
EXPECTED_LOADER_SHA = P.EXPECTED_LOADER_SHA256
EXPECTED_INDEX_SHA = P.EXPECTED_INDEX_SHA256
EXPECTED_APP_SHA = P.EXPECTED_APP_SHA256
EXPECTED_GC_KIND_CONSTANTS = {
    "minor": 1,
    "minor_mark_sweep": 2,
    "major": 4,
    "incremental": 8,
    "weakcb": 16,
}
EXPECTED_GC_KIND_MAP = {
    "1": "minor",
    "2": "minor_mark_sweep",
    "4": "major",
    "8": "incremental",
    "16": "weakcb",
}
EXPECTED_GC_KIND_KEYS = {
    "minor",
    "minor_mark_sweep",
    "major",
    "incremental",
    "weakcb",
    "unknown",
}
SUPERSEDED_REPORT_SHA256 = (
    "387e51be194a7e5b5caa277de3cf95448726363ad13cd2ed8e35dda8a55b1c57"
)


def _ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        sys.argv.remove("--in-netns")
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required for isolated tests")
    os.execv(
        unshare,
        [unshare, "-Urn", sys.executable, str(Path(__file__).resolve()), *sys.argv[1:], "--in-netns"],
    )


def setUpModule() -> None:
    network = P.enforce_network_policy()
    if network["interfaces"] != ["lo"] or network["default_route_present"]:
        raise RuntimeError("test network isolation mismatch")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def make_isolated_root(prefix: str) -> Path:
    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix=prefix, dir=base))
    (root / "home").mkdir()
    (root / "work").mkdir()
    return root


def fixture_env(root: Path, *, opt_in: bool, out_mode: str, out_path: Path) -> dict:
    env = {
        "HOME": str(root / "home"),
        "TMPDIR": str(root),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "NODE_OPTIONS": f"--require {PRELOAD}",
        "J12_PROBE_SAMPLE_MS": "40",
        "J12_PROBE_SEGMENT_MS": "80",
    }
    if out_mode == "dir":
        env["J12_PROBE_DIR"] = str(out_path)
    else:
        env["J12_PROBE_OUT"] = str(out_path)
    if opt_in:
        env["J12_PROFILE_OPT_IN"] = "1"
    for key in (
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "COPILOT_GITHUB_TOKEN",
        "COPILOT_PROVIDER_API_KEY",
        "COPILOT_PROVIDER_BEARER_TOKEN",
    ):
        if key in env:
            raise RuntimeError("credential variable in fixture env")
    return env


def run_fixture(*, opt_in: bool = True, out_mode: str = "out", expose_gc: bool = True) -> dict:
    root = make_isolated_root("j12-test-")
    try:
        work = root / "work"
        app_path = work / "app.js"
        shutil.copyfile(FIXTURE, app_path)
        out_path = root / "probe.json" if out_mode == "out" else root / "probes"
        if out_mode == "dir":
            out_path.mkdir(mode=0o700)
        env = fixture_env(root, opt_in=opt_in, out_mode=out_mode, out_path=out_path)
        argv = [str(ENGINE)]
        if expose_gc:
            argv.append("--expose-gc")
        argv.append(str(app_path))
        proc = subprocess.Popen(
            argv,
            cwd=str(work),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        stdout, stderr = proc.communicate(timeout=30)
        probes = {}
        if out_mode == "out":
            if out_path.is_file():
                probes["single"] = (out_path, json.loads(out_path.read_text(encoding="utf-8")))
        else:
            for probe_path in sorted(out_path.glob("probe-*.json")):
                key = probe_path.name
                probes[key] = (probe_path, json.loads(probe_path.read_text(encoding="utf-8")))
        result = {
            "returncode": proc.returncode,
            "pid": proc.pid,
            "stdout": stdout,
            "stderr": stderr,
            "app_path": app_path,
            "app_sha256": sha256_file(app_path),
            "root": root,
            "out_path": out_path,
            "probes": probes,
        }
        # Keep probes in memory only; remove the disposable root now.
        result["probe_dir_exists_after"] = out_path.exists() if out_mode == "dir" else None
        return result
    finally:
        shutil.rmtree(root, ignore_errors=True)


def walk_keys(value):
    if isinstance(value, dict):
        for key, child in value.items():
            yield key
            yield from walk_keys(child)
    elif isinstance(value, list):
        for item in value:
            yield from walk_keys(item)


class PreloadFixtureTests(unittest.TestCase):
    def test_preload_inert_without_opt_in(self):
        res = run_fixture(opt_in=False, out_mode="out")
        self.assertEqual(res["returncode"], 0)
        self.assertEqual(res["probes"], {})
        self.assertFalse(res["out_path"].exists())
        self.assertIn("ENDREPLY0000", res["stdout"])
        self.assertIn("ENDREPLY0001", res["stdout"])

    def test_probe_active_in_correct_engine_process_and_sanitized(self):
        res = run_fixture(opt_in=True, out_mode="out")
        self.assertEqual(res["returncode"], 0, res["stderr"])
        self.assertIn("single", res["probes"])
        probe = res["probes"]["single"][1]
        ident = probe["identity"]
        probes = probe["probes"]
        self.assertEqual(probe["schema"], R.PROBE_SCHEMA)
        self.assertTrue(probe["opt_in"])
        self.assertEqual(ident["pid"], res["pid"])
        self.assertEqual(ident["ppid"], os.getpid())
        self.assertEqual(ident["runtime_version"], EXPECTED_ENGINE_VERSION)
        self.assertEqual(ident["self_exe_sha256"], sha256_file(ENGINE))
        self.assertEqual(ident["entry_script_sha256"], res["app_sha256"])
        self.assertEqual(ident["preload_sha256"], sha256_file(PRELOAD))
        self.assertTrue(ident["node_options_has_require"])
        self.assertTrue(ident["main_thread"])
        self.assertTrue(probes["gc_observer_connected"])
        self.assertGreater(probes["gc_observer_events"], 0)
        self.assertGreater(probes["heap_statistics_calls"], 0)
        self.assertTrue(probes["event_loop_delay_enabled"])
        self.assertTrue(probes["stdout_marker_hook_active"])
        self.assertGreater(probes["stdout_writes_observed"], 0)
        self.assertTrue(probes["periodic_sampler_started"])
        self.assertTrue(probes["inspector_session_connected"])
        self.assertTrue(probes["profiler_started"])
        self.assertGreater(probes["profiler_segments_closed"], 0)
        self.assertEqual(probes["probe_turns_observed"], 2)
        self.assertEqual(sorted(t["turn"] for t in probe["turns"]), [0, 1])
        self.assertFalse(probe["calibration"]["forced_gc_used"])
        self.assertIn("local in-process node:inspector", probe["calibration"]["inspector_mode"])
        self.assertFalse(probe["calibration"]["network_debugger"])
        self.assertGreater(probe["heap"]["samples_count"], 0)
        self.assertGreater(probe["heap"]["peak"]["heap_used_bytes"], 0)
        self.assertIn("old_space", probe["heap"]["last_spaces_used_bytes"])
        self.assertGreater(probe["gc"]["total_events"], 0)
        self.assertFalse(probe["gc"]["forced_gc_used_by_probe"])
        self.assertEqual(probe["gc"]["kind_constants"], EXPECTED_GC_KIND_CONSTANTS)
        self.assertEqual(probe["gc"]["kind_map"], EXPECTED_GC_KIND_MAP)
        self.assertEqual(set(probe["gc"]["by_kind"]), EXPECTED_GC_KIND_KEYS)
        self.assertEqual(sum(probe["gc"]["by_kind"].values()), probe["gc"]["total_events"])
        # The fixture calls global.gc() under --expose-gc; pinned Node 24 emits
        # kind 4 (NODE_PERFORMANCE_GC_MAJOR), which an incorrect old table
        # mislabeled as incremental. Confirm runtime-constant mapping explicitly.
        self.assertGreater(probe["gc"]["by_kind"]["major"], 0)
        self.assertGreaterEqual(probe["gc"]["by_kind"]["minor_mark_sweep"], 0)
        self.assertTrue(probe["event_loop_delay"]["enabled"])
        self.assertTrue(probe["event_loop_delay"]["profiling_diagnostic_only"])
        for key in ("min_ms", "max_ms", "mean_ms", "stddev_ms", "p50_ms", "p99_ms"):
            val = probe["event_loop_delay"].get(key)
            self.assertTrue(val is None or (isinstance(val, (int, float)) and 0 <= val < 10000), (key, val))
        cpu = probe["cpu_profile"]
        self.assertGreater(cpu["samples_total"], 0)
        self.assertGreater(cpu["segments_closed"], 0)
        self.assertEqual(set(cpu["categories"]), {"app_js", "node_builtin_js", "other_js", "probe_js", "gc", "native", "idle", "program"})
        self.assertGreater(cpu["categories"]["app_js"]["samples"], 0)
        self.assertTrue(cpu["families"])
        self.assertTrue(cpu["app_source_positions"])
        app_lines = [item for item in cpu["app_source_positions"] if item["script_label"] == "app_bundle"]
        self.assertTrue(app_lines)
        self.assertTrue(all(item["line"] >= 1 and item["column"] >= 1 for item in app_lines))
        R.assert_sanitized(probe, "fixture_probe")
        raw = json.dumps(probe, sort_keys=True)
        for sentinel in (
            str(res["root"]),
            "CTXMARK_SECRET_PROMPT_DO_NOT_LEAK",
            "DO_NOT_LEAK_SOURCE",
            "secretFunctionName",
            "app.js",
            "file://",
            "/tmp/",
        ):
            self.assertNotIn(sentinel, raw)

    def test_probe_dir_writes_pid_scoped_aggregate_file(self):
        res = run_fixture(opt_in=True, out_mode="dir")
        self.assertEqual(res["returncode"], 0, res["stderr"])
        self.assertTrue(res["probe_dir_exists_after"])
        names = list(res["probes"].keys())
        self.assertEqual(names, [f"probe-{res['pid']}.json"])
        probe = res["probes"][names[0]][1]
        self.assertEqual(probe["identity"]["pid"], res["pid"])
        self.assertEqual(probe["probes"]["probe_turns_observed"], 2)
        R.assert_sanitized(probe, "fixture_probe_dir")


class SanitizerTests(unittest.TestCase):
    def test_sanitizer_accepts_schema_slash_and_rejects_sensitive_values(self):
        R.assert_sanitized({"schema": "ozma-js-j12-probe/1", "value": "plain summary"})
        bad_values = [
            "/tmp/secret",
            "/applications/data/project",
            "node_modules/pkg",
            "file:///tmp/x",
            "app.js",
            "CTXMARK_0000",
            "ENDREPLY0000",
            "const record_0 = {}",
            "generate a sample",
            "SECRET_PROMPT_SENTINEL",
            "DO_NOT_LEAK_SENTINEL",
        ]
        for bad in bad_values:
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    R.assert_sanitized({"nested": [{"text": bad}]})

    def test_report_has_no_raw_profile_heap_dump_or_prompt_fields(self):
        self.assertTrue(REPORT.is_file(), "run run_profile.py first to generate sanitized evidence")
        raw = REPORT.read_text(encoding="utf-8")
        R.assert_sanitized(json.loads(raw), "stored_report")
        for forbidden in (
            "rawProfile",
            "heapSnapshot",
            "heapsnapshot",
            "timeDeltas",
            "CTXMARK",
            "ENDREPLY",
            "DO_NOT_LEAK",
            "SECRET_PROMPT",
        ):
            self.assertNotIn(forbidden, raw)


class GeneratedReportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not REPORT.is_file():
            raise AssertionError("run run_profile.py before tests")
        cls.report = json.loads(REPORT.read_text(encoding="utf-8"))
        cls.raw = REPORT.read_text(encoding="utf-8")

    def test_schema_and_no_timing_claim_fields(self):
        r = self.report
        self.assertEqual(r["schema"], "ozma-js-j12-profiling-report/1")
        self.assertTrue(r["no_timing_claims"])
        self.assertTrue(r["execution"]["elapsed_time_omitted"])
        keys = list(walk_keys(r))
        for forbidden in ("elapsed", "elapsed_s", "wall_time", "duration", "latency", "throughput", "timestamp"):
            offending = [
                key
                for key in keys
                if forbidden in key.lower() and key != "elapsed_time_omitted"
            ]
            self.assertEqual(offending, [], forbidden)
        self.assertNotIn("timeDeltas", self.raw)
        self.assertNotIn("elapsed_s", self.raw)
        self.assertEqual(r["calibration"]["forced_gc_used"], False)
        self.assertEqual(r["calibration"]["no_network_debugger"], True)

    def test_parity_completion_markers_and_accounting(self):
        r = self.report
        turns = r["execution"]["turns_per_arm"]
        self.assertGreaterEqual(turns, 30)
        self.assertEqual(r["execution"]["lines_per_response"], 1000)
        parity = r["parity"]
        self.assertTrue(parity["both_arms_completed"])
        self.assertTrue(parity["both_clean_exit_via_exit_command"])
        self.assertTrue(parity["identical_visible_markers"])
        self.assertTrue(parity["all_probes_active_in_correct_process"])
        self.assertTrue(parity["launcher_plus_app_child_process_tree_both_arms"])
        self.assertTrue(parity["probe_file_deleted_after_sanitized_extraction"])
        self.assertFalse(parity["raw_temp_evidence_retained"])
        self.assertEqual(parity["marker_count_per_arm"], turns)
        for arm_name in ("loader_default", "loader_optimize"):
            arm = r["arms"][arm_name]
            with self.subTest(arm=arm_name):
                self.assertTrue(arm["completed"])
                self.assertEqual(arm["completion_errors"], [])
                self.assertEqual(arm["close"]["method"], "exit")
                self.assertTrue(arm["close"]["clean"])
                self.assertEqual(arm["close"]["exit_status"], 0)
                self.assertIsNone(arm["close"]["signal"])
                self.assertEqual(arm["visible_markers"]["observed"], turns)
                self.assertEqual(arm["visible_markers"]["expected"], turns)
                self.assertEqual(arm["visible_markers"]["missing"], 0)
                self.assertTrue(arm["visible_markers"]["sequence_matches_expected"])
                self.assertEqual(arm["visible_markers"]["sequence_sha256"], r["parity"]["visible_marker_sequence_sha256"])
                counts = arm["counts"]
                self.assertTrue(counts["request_count_ok"])
                self.assertTrue(counts["response_count_ok"])
                self.assertTrue(counts["output_marker_count_ok"])
                self.assertEqual(counts["provider_request_count"], turns)
                self.assertEqual(counts["server_response_count"], turns)
                self.assertEqual(counts["extra_provider_request_count"], 0)
                self.assertEqual(counts["observed_output_marker_count"], turns)
                self.assertTrue(arm["request_response"]["requests_have_current_prompt_marker"])
                self.assertTrue(arm["request_response"]["responses_have_current_end_marker"])
                self.assertFalse(arm["request_response"]["auth_headers_present"] if "auth_headers_present" in arm["request_response"] else arm["request_fields"]["auth_headers_present"])
                self.assertEqual(arm["request_fields"]["auth_headers_present"], False)
                self.assertEqual(arm["tool_grants"], [])
                self.assertEqual(arm["workspace"]["trusted_folder_persisted"], False)
                self.assertEqual(arm["workspace"]["workdir_unchanged"], True)
                self.assertEqual(arm["workspace"]["disposable_cleaned"], True)
                self.assertEqual(arm["workspace"]["empty_at_start"], True)
                self.assertEqual(arm["compaction"]["observed"], False)
                self.assertEqual(arm["compaction"]["request_bytes_monotonic_non_decreasing"], True)

    def test_correct_process_probe_verification(self):
        r = self.report
        for arm_name in ("loader_default", "loader_optimize"):
            arm = r["arms"][arm_name]
            pv = arm["probe_verification"]
            with self.subTest(arm=arm_name):
                self.assertEqual(pv["probe_files_observed"], 2)
                self.assertTrue(pv["app_child_probe_observed"])
                self.assertTrue(pv["launcher_probe_observed"])
                self.assertEqual(pv["probe_files_observed"], 2)
                self.assertTrue(pv["app_child_is_child_of_pty_root"])
                self.assertTrue(pv["app_child_role_hints_match"])
                self.assertTrue(pv["launcher_pid_matches_pty_child"])
                self.assertTrue(pv["launcher_entry_script_sha_matches_loader"])
                self.assertTrue(pv["launcher_role_hint_is_not_app_child"])
                self.assertTrue(pv["entry_script_sha_matches_index"])
                self.assertTrue(pv["self_exe_sha_matches_engine"])
                self.assertTrue(pv["runtime_version_matches_expected"])
                self.assertTrue(pv["preload_sha_matches_current_file"])
                self.assertEqual(pv["app_child_runtime_version"], EXPECTED_ENGINE_VERSION)
                self.assertEqual(pv["app_child_entry_script_sha256"], EXPECTED_INDEX_SHA)
                self.assertEqual(pv["launcher_entry_script_sha256"], EXPECTED_LOADER_SHA)
                self.assertEqual(pv["app_child_pid"], arm["process_tree"]["app_child_pid"])
                self.assertEqual(pv["pty_child_pid"], arm["process_tree"]["launcher_pid"])
                self.assertNotEqual(pv["app_child_pid"], pv["pty_child_pid"])
                self.assertEqual(pv["app_child_ppid"], pv["pty_child_pid"])
                self.assertEqual(pv["launcher_ppid_matches_runner"], True)
                self.assertTrue(pv["all_probes_active"])
                self.assertTrue(all(pv["probes_active"][k] is True for k in pv["probes_active"] if k != "probe_turns_observed"))
                self.assertEqual(pv["probes_active"]["probe_turns_observed"], r["execution"]["turns_per_arm"])
                self.assertTrue(all(pv["launcher_probes_active"].values()))
                self.assertEqual(pv["probe_error_count"], 0)
                self.assertTrue(pv["private_probe_files_deleted"])
                tree = arm["process_tree"]
                self.assertEqual(tree["expected_process_count"], 2)
                self.assertEqual(tree["process_count_min"], 2)
                self.assertEqual(tree["process_count_max"], 2)
                self.assertTrue(tree["matches_launcher_plus_app_child"])
                self.assertTrue(tree["launcher_and_app_child_pids_distinct"])

    def test_memory_evidence_and_ownership_conclusions(self):
        r = self.report
        turns = r["execution"]["turns_per_arm"]
        for arm_name in ("loader_default", "loader_optimize"):
            arm = r["arms"][arm_name]
            mem = arm["memory"]
            tree = mem["tree_proc_sampling"]
            v8 = mem["v8_and_external_probe"]
            with self.subTest(arm=arm_name):
                self.assertGreater(tree["peak_pss_kib"], 0)
                self.assertGreater(tree["peak_pss_anon_kib"], 0)
                self.assertGreater(tree["peak_pss_file_kib"], 0)
                self.assertGreater(tree["peak_rss_kib"], 0)
                turn_series = r["per_turn_memory_series"][arm_name]
                self.assertEqual(len(turn_series), turns)
                self.assertEqual(mem["probe_turn_snapshots_observed"], turns)
                self.assertEqual(mem["probe_turn_snapshots_matched"], turns)
                self.assertGreater(v8["samples_count"], 1)
                self.assertGreater(v8["peak"]["heap_used_bytes"], 0)
                self.assertGreater(v8["peak"]["heap_total_bytes"], 0)
                self.assertGreater(v8["peak"]["external_bytes"], 0)
                self.assertGreater(v8["peak"]["array_buffers_bytes"], 0)
                self.assertIn("old_space", v8["peak_spaces_used_bytes"])
                self.assertIn("large_object_space", v8["peak_spaces_used_bytes"])
                self.assertFalse(arm["gc"]["forced_gc_used_by_probe"])
                self.assertTrue(arm["gc"]["observer_connected"])
                self.assertGreater(arm["gc"]["total_events"], 0)
                self.assertEqual(arm["gc"]["kind_constants"], EXPECTED_GC_KIND_CONSTANTS)
                self.assertEqual(arm["gc"]["kind_map"], EXPECTED_GC_KIND_MAP)
                self.assertEqual(set(arm["gc"]["by_kind"]), EXPECTED_GC_KIND_KEYS)
                self.assertEqual(sum(arm["gc"]["by_kind"].values()), arm["gc"]["total_events"])
                for kind_name, kind_count in arm["gc"]["by_kind"].items():
                    self.assertIsInstance(kind_count, int, kind_name)
                    self.assertGreaterEqual(kind_count, 0, kind_name)
                self.assertIn("minor_mark_sweep", arm["gc"]["by_kind"])
                self.assertTrue(arm["event_loop_delay"]["enabled"])
                self.assertTrue(arm["event_loop_delay"]["profiling_diagnostic_only"])
                for key in ("min_ms", "max_ms", "mean_ms", "stddev_ms", "p50_ms", "p99_ms"):
                    self.assertIsInstance(arm["event_loop_delay"][key], (int, float))
                    self.assertGreaterEqual(arm["event_loop_delay"][key], 0)
                    self.assertLess(arm["event_loop_delay"][key], 10000)
                launcher = arm["launcher_probe"]
                self.assertTrue(launcher["observed"])
                self.assertTrue(all(launcher["probes_active"].values()))
                self.assertLess(launcher["heap"]["peak"]["heap_used_bytes"], v8["peak"]["heap_used_bytes"])
                self.assertEqual(launcher["gc"]["kind_constants"], EXPECTED_GC_KIND_CONSTANTS)
                self.assertEqual(launcher["gc"]["kind_map"], EXPECTED_GC_KIND_MAP)
                self.assertEqual(set(launcher["gc"]["by_kind"]), EXPECTED_GC_KIND_KEYS)
                self.assertEqual(sum(launcher["gc"]["by_kind"].values()), launcher["gc"]["total_events"])

        comp = r["comparisons"]["metrics"]
        self.assertLess(comp["peak_pss_kib"]["optimize_for_size"], comp["peak_pss_kib"]["default"])
        self.assertLess(comp["peak_pss_anon_kib"]["optimize_for_size"], comp["peak_pss_anon_kib"]["default"])
        self.assertLess(comp["peak_heap_used_bytes"]["optimize_for_size"], comp["peak_heap_used_bytes"]["default"])
        self.assertLess(comp["peak_heap_total_bytes"]["optimize_for_size"], comp["peak_heap_total_bytes"]["default"])
        self.assertLess(comp["last_heap_used_bytes"]["optimize_for_size"], comp["last_heap_used_bytes"]["default"])
        self.assertLess(abs(comp["peak_external_bytes"]["delta_pct"]), 5.0)
        self.assertEqual(comp["peak_array_buffers_bytes"]["delta"], 0)
        self.assertIn("gc_minor_mark_sweep", comp)
        self.assertEqual(comp["gc_minor_mark_sweep"]["default"], r["arms"]["loader_default"]["gc"]["by_kind"]["minor_mark_sweep"])
        self.assertEqual(comp["gc_minor_mark_sweep"]["optimize_for_size"], r["arms"]["loader_optimize"]["gc"]["by_kind"]["minor_mark_sweep"])
        self.assertEqual(comp["gc_major"]["default"], r["arms"]["loader_default"]["gc"]["by_kind"]["major"])
        self.assertEqual(comp["gc_major"]["optimize_for_size"], r["arms"]["loader_optimize"]["gc"]["by_kind"]["major"])
        self.assertGreater(comp["gc_total_events"]["optimize_for_size"], comp["gc_total_events"]["default"])

        own = r["ownership_conclusions"]
        rep = own["representation_attribution"]
        boundary = rep["process_boundary"]
        self.assertTrue(boundary["two_process_launcher_and_app_child_both_arms"])
        self.assertTrue(boundary["launcher_spawns_application_child"])
        self.assertTrue(boundary["probe_pid_is_application_child_both_arms"])
        self.assertTrue(boundary["launcher_probe_pid_is_pty_root_both_arms"])
        self.assertTrue(boundary["app_child_heap_dominates_launcher_heap"])
        self.assertTrue(rep["v8_heap_dominant_over_external"])
        self.assertTrue(rep["external_and_array_buffer_memory"]["external_is_small_fraction_of_v8_heap"])
        self.assertTrue(rep["v8_js_heap"]["size_policy_changed_heap_retention"])
        edge = own["retaining_edge_assessment"]
        self.assertFalse(edge["raw_heap_snapshot_collected"])
        self.assertFalse(edge["raw_cpu_profile_saved"])
        self.assertFalse(edge["per_object_retaining_edges_established"])
        self.assertIn("no native backing", edge["conclusion"].lower())
        self.assertTrue(own["stop_boundary"])
        self.assertIn("Ownership conclusion", own["summary"])

    def test_cpu_profile_attribution_and_repeated_work(self):
        r = self.report
        for arm_name in ("loader_default", "loader_optimize"):
            arm = r["arms"][arm_name]
            cpu = arm["cpu_profile"]
            with self.subTest(arm=arm_name):
                self.assertGreater(cpu["samples_total"], 0)
                self.assertGreater(cpu["segments_closed"], 0)
                cats = cpu["categories"]
                self.assertEqual(sum(v["samples"] for v in cats.values()), cpu["samples_total"])
                self.assertEqual(cats["app_js"]["samples"] + cats["node_builtin_js"]["samples"] + cats["other_js"]["samples"], cpu["js_vs_gc_vs_native"]["js_samples"])
                self.assertEqual(cats["gc"]["samples"], cpu["js_vs_gc_vs_native"]["gc_samples"])
                self.assertEqual(cats["native"]["samples"], cpu["js_vs_gc_vs_native"]["native_samples"])
                self.assertGreater(cpu["js_vs_gc_vs_native"]["js_samples"], 0)
                self.assertGreater(cpu["js_vs_gc_vs_native"]["gc_samples"], 0)
                self.assertGreater(cpu["js_vs_gc_vs_native"]["native_samples"], 0)
                self.assertTrue(cpu["families"])
                self.assertTrue(cpu["app_source_positions"])
                self.assertTrue(all(item["script_label"] in ("app_bundle", "index_bundle", "loader_bundle") for item in cpu["app_source_positions"]))
                self.assertTrue(all(item["line"] >= 1 and item["column"] >= 1 for item in cpu["app_source_positions"]))
                self.assertTrue(any(item["repeated_across_segments"] for item in cpu["families"]))
        rw = r["repeated_work_conclusions"]
        self.assertTrue(rw["default"]["top_work_families"])
        self.assertTrue(rw["optimize_for_size"]["top_work_families"])
        self.assertTrue(rw["default"]["top_repeated_app_source_positions"])
        self.assertTrue(rw["optimize_for_size"]["top_repeated_app_source_positions"])
        self.assertTrue(rw["summary"]["default_repeated_family_names"])
        self.assertTrue(rw["summary"]["optimize_repeated_family_names"])
        self.assertTrue(rw["summary"]["default_repeated_source_positions"])
        self.assertTrue(rw["summary"]["optimize_repeated_source_positions"])
        self.assertIn("not", rw["summary"]["conclusion"].lower())

    def test_unchanged_inputs_and_pins(self):
        r = self.report
        pins = r["pins"]
        self.assertTrue(pins["all_source_inputs_unchanged"])
        self.assertEqual(pins["copilot_version"], P.EXPECTED_COPILOT_VERSION)
        self.assertEqual(pins["engine_runtime_version"], EXPECTED_ENGINE_VERSION)
        self.assertEqual(pins["pty_engine24_sha256"], pins["pty_engine24_sha256_after"])
        self.assertEqual(pins["preload_sha256"], pins["preload_sha256_after"])
        self.assertEqual(pins["runner_sha256"], pins["runner_sha256_after"])
        self.assertEqual(pins["package_tree_sha256"], pins["package_tree_sha256_after"])
        self.assertEqual(pins["pty_engine24_sha256"], sha256_file(R.NEWER_PTY))
        self.assertEqual(pins["preload_sha256"], sha256_file(PRELOAD))
        self.assertEqual(pins["runner_sha256"], sha256_file(PROFILING / "run_profile.py"))
        self.assertEqual(pins["loader_sha256"], EXPECTED_LOADER_SHA)
        self.assertEqual(pins["index_sha256"], EXPECTED_INDEX_SHA)
        self.assertEqual(pins["app_sha256"], EXPECTED_APP_SHA)
        self.assertTrue(r["execution"]["isolation"]["upstream_and_sibling_files_untouched"])
        self.assertEqual(r["execution"]["isolation"]["network"]["interfaces"], ["lo"])
        self.assertFalse(r["execution"]["isolation"]["network"]["default_route_present"])


class SupersededEvidenceTests(unittest.TestCase):
    def test_original_evidence_preserved_and_labelled_superseded(self):
        sup = PROFILING / "results" / "superseded"
        old_report = sup / "j12_profiling_report.gc_kind_mapping_incorrect.json"
        self.assertTrue(old_report.is_file())
        self.assertEqual(sha256_file(old_report), SUPERSEDED_REPORT_SHA256)
        old_data = json.loads(old_report.read_text(encoding="utf-8"))
        old_kinds = old_data["arms"]["loader_default"]["gc"]["by_kind"]
        self.assertNotIn("minor_mark_sweep", old_kinds)
        self.assertNotIn("kind_constants", old_data["arms"]["loader_default"]["gc"])
        self.assertTrue((sup / "tests.gc_kind_mapping_incorrect.txt").is_file())
        self.assertTrue((sup / "README.gc_kind_mapping_incorrect.md").is_file())
        label = (sup / "README.md").read_text(encoding="utf-8").lower()
        self.assertIn("superseded", label)
        self.assertIn("minor_mark_sweep", label)
        self.assertIn("incorrect", label)
        current = json.loads(REPORT.read_text(encoding="utf-8"))
        self.assertIn("minor_mark_sweep", current["arms"]["loader_default"]["gc"]["by_kind"])
        self.assertEqual(
            current["arms"]["loader_default"]["gc"]["kind_constants"],
            EXPECTED_GC_KIND_CONSTANTS,
        )


if __name__ == "__main__":
    _ensure_netns()
    unittest.main(verbosity=2)
