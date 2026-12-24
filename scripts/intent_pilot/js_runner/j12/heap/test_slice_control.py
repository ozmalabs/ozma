#!/usr/bin/env python3
"""Automated tests for the J12 string-slices targeted control."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True

HERE = Path(__file__).resolve().parent
NEWER = HERE.parents[1] / "session" / "newer"
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
if str(NEWER) not in sys.path:
    sys.path.insert(0, str(NEWER))

import run_heap as rh  # noqa: E402
import slice_control as sc  # noqa: E402

REPORT = HERE / "results" / "j12_slices_report.json"


def test_flag_capability() -> None:
    engine = sc.DEFAULT_ENGINE24.resolve(strict=True)
    cap = sc.check_string_slices_flag(engine)
    assert cap["available"] is True
    assert cap["v8_options_probe_exit_zero"] is True
    assert cap["v8_options_lists_string_slices"] is True
    assert cap["v8_options_marks_default_enabled"] is True
    assert cap["no_slices_probe_exit_zero"] is True
    assert cap["no_slices_probe_stderr_empty"] is True
    assert cap["no_slices_present_in_exec_argv"] is True
    missing = sc.check_string_slices_flag(Path("/tmp/opencode/ozma-js-does-not-exist"))
    assert missing["available"] is False
    print("PASS flag_capability_and_unavailable_stop_control")


def make_slice_fixture(path: Path) -> None:
    node_types = [
        "hidden",
        "array",
        "string",
        "object",
        "code",
        "closure",
        "regexp",
        "number",
        "native",
        "synthetic",
        "concatenated string",
        "sliced string",
        "symbol",
        "bigint",
        "object shape",
    ]
    edge_types = ["context", "element", "property", "internal", "hidden", "shortcut", "weak"]
    node_fields = ["type", "name", "id", "self_size", "edge_count", "detachedness"]
    edge_fields = ["type", "name_or_index", "to_node"]
    F = len(node_fields)
    strings = [
        "",
        "direct",
        "holder",
        "row",
        "parent",
        "big-slice-parent",
        "direct-parent",
        "(sliced string)",
    ]
    synthetic, obj, string, sliced = 9, 3, 2, 11
    # node0 root -> node1 object; node1 direct->node4 parent, holder->node2 slice, row->node5 slice
    # node2 slice parent->node3 parent-only; node5 slice parent->node4 direct parent
    nodes_spec = [
        (synthetic, 0, 0, [(1, 0, 1)]),
        (obj, 0, 100, [(2, 1, 4), (2, 2, 2), (2, 3, 5)]),
        (sliced, 7, 32, [(3, 4, 3)]),
        (string, 5, 2000, []),
        (string, 6, 3000, []),
        (sliced, 7, 32, [(3, 4, 4)]),
    ]
    nodes: list[int] = []
    edges: list[int] = []
    for idx, (t, name, self_size, node_edges) in enumerate(nodes_spec):
        nodes.extend([t, name, idx * 2 + 1, self_size, len(node_edges), 0])
        for et, ni, target in node_edges:
            edges.extend([et, ni, target * F])
    data = {
        "snapshot": {
            "meta": {
                "node_fields": node_fields,
                "node_types": [node_types, "string", "number", "number", "number", "number"],
                "edge_fields": edge_fields,
                "edge_types": [edge_types, "string_or_number", "node"],
            },
            "node_count": len(nodes_spec),
            "edge_count": len(edges) // 3,
            "trace_function_count": 0,
            "extra_native_bytes": 0,
        },
        "nodes": nodes,
        "edges": edges,
        "trace_function_infos": [],
        "trace_tree": [],
        "samples": [],
        "locations": [],
        "strings": strings,
    }
    path.write_text(json.dumps(data), encoding="utf-8")


def test_slice_parser_fixture(tmp: Path) -> None:
    parser_bin = sc.build_slice_parser(sc.SLICE_PARSER_BIN)
    snap = tmp / "slice_fixture.heapsnapshot"
    make_slice_fixture(snap)
    metrics = sc.parse_slice_metrics(parser_bin, snap, 7)
    assert metrics["sliced_string_nodes"] == 2
    assert metrics["sliced_string_shallow_bytes"] == 64
    assert metrics["sliced_parent_edge_count"] == 2
    assert metrics["sliced_parent_unique_count"] == 2
    assert metrics["sliced_parent_shallow_bytes"] == 5000
    assert metrics["sliced_parent_large_unique_count"] == 2
    assert metrics["sliced_parent_large_shallow_bytes"] == 5000
    assert metrics["sliced_nodes_with_parent_self_size_ge_1024"] == 2
    assert metrics["sliced_parent_only_retained_by_slice_edges_count"] == 1
    assert metrics["sliced_parent_only_retained_by_slice_edges_shallow_bytes"] == 2000
    assert metrics["sliced_parent_reachable_without_slice_parent_edges_count"] == 1
    assert metrics["sliced_parent_reachable_without_slice_parent_edges_shallow_bytes"] == 3000
    assert metrics["heap_self_size_total_bytes"] == 5164
    bad = tmp / "bad_slice.heapsnapshot"
    bad.write_text("{bad", encoding="utf-8")
    proc = subprocess.run(
        [str(parser_bin), "--snapshot", str(bad)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=30,
    )
    assert proc.returncode != 0
    print("PASS slice_parser_fixture_parent_retention_and_negative")


def test_probe_hook_opt_in(tmp: Path) -> None:
    engine = sc.DEFAULT_ENGINE24.resolve(strict=True)
    script = tmp / "other_script.js"
    script.write_text("setTimeout(() => {}, 30);\n", encoding="utf-8")
    for name, with_profile, wrong_role, with_require in (
        ("no_profile", False, False, True),
        ("wrong_role", True, True, True),
        ("no_require", True, False, False),
    ):
        ctrl = tmp / f"probe_{name}"
        ctrl.mkdir(mode=0o700)
        home = tmp / "home"
        tdir = tmp / "tmp"
        home.mkdir(exist_ok=True, mode=0o700)
        tdir.mkdir(exist_ok=True, mode=0o700)
        env = {
            "HOME": str(home),
            "TMPDIR": str(tdir),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "J12_CONTROL_DIR": str(ctrl),
        }
        if with_profile:
            env["J12_HEAP_PROFILE"] = "1"
        cmd = [str(engine)]
        if with_require:
            cmd.extend(["--require", str(sc.SLICE_PROBE)])
        if wrong_role:
            cmd.append(str(script))
        else:
            cmd.extend(["-e", "setTimeout(() => {}, 30);"])
        proc = subprocess.run(
            cmd,
            env=env,
            cwd=str(tmp),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=20,
        )
        assert proc.returncode == 0
        assert not any(p.is_file() for p in ctrl.rglob("*"))
    print("PASS probe_hook_opt_in_wrong_role_and_no_require_controls")


def test_stored_slice_report() -> None:
    assert REPORT.is_file(), "slice report missing"
    raw_text = REPORT.read_text(encoding="utf-8")
    for token in rh.FORBIDDEN_REPORT_SUBSTRINGS:
        assert token not in raw_text, f"forbidden token in slice report: {token}"
    report = json.loads(raw_text)
    rh.sanitize_report_value(report)
    assert report["schema"] == 1
    assert report["status"] == "completed" and report["completed"] is True
    assert report["profiling_run_not_for_timing"] is True
    assert report["timing_claim"] is False
    assert report["no_live_release_claim"] is True
    assert report["flag"] == "--no-string-slices"
    cap = report["flag_capability"]
    assert cap["available"] is True
    for key in (
        "v8_options_probe_exit_zero",
        "v8_options_lists_string_slices",
        "v8_options_marks_default_enabled",
        "no_slices_probe_exit_zero",
        "no_slices_probe_stderr_empty",
        "no_slices_present_in_exec_argv",
    ):
        assert cap[key] is True, key
    ev = report["original_evidence"]
    assert ev["intact"] is True
    assert rh.sha256_file(HERE / "results" / "j12_heap_report.json") == ev["original_report_sha256"]
    assert rh.sha256_file(HERE / "results" / "tests.txt") == ev["original_tests_sha256"]
    assert rh.sha256_file(HERE / "heap_hook.cjs") == ev["original_v8_hook_sha256"]
    assert rh.sha256_file(HERE / "run_heap.py") == ev["original_runner_sha256"]
    assert rh.sha256_file(HERE / "parser" / "src" / "main.rs") == ev["original_parser_source_sha256"]
    assert rh.sha256_file(HERE / "test_j12_heap.py") == ev["original_test_file_sha256"]
    assert report["package"]["unchanged"] is True
    assert report["sibling_pty_engine24_unchanged"] is True
    assert report["hooks"]["v8_profiler_hook_unchanged"] is True
    assert report["hooks"]["slice_probe_hook_unchanged"] is True
    assert report["network"]["interfaces"] == ["lo"]
    assert report["network"]["external_connect"] == "denied"
    assert report["network"]["default_route_present"] is False

    dc = report["direct_flag_control"]
    assert dc["flag_effect"] == "no_observable_sliced_string_removal_or_copy"
    assert dc["sliced_nodes_unchanged"] is True
    assert dc["parent_slice_retention_unchanged"] is True
    assert dc["user_slices_retained_default"] == 4
    assert dc["user_slices_retained_no_string_slices"] == 4
    assert dc["large_parent_shallow_default"] == 5224
    assert dc["large_parent_shallow_no_string_slices"] == 5224
    assert dc["parent_only_slice_retained_shallow_default"] > 0
    assert dc["parent_only_slice_retained_shallow_no_string_slices"] == dc["parent_only_slice_retained_shallow_default"]
    assert dc["raw_snapshots_deleted"] == 2
    assert dc["raw_snapshots_remaining"] == 0
    assert dc["disposable_root_removed"] is True
    assert dc["delta_no_string_slices_minus_default"]["sliced_string_nodes"] == 0
    assert dc["delta_no_string_slices_minus_default"]["sliced_string_shallow_bytes"] == 0

    arms = report["arms"]
    assert set(arms) == {"default", "no_string_slices"}
    for name, expected_flag in (("default", False), ("no_string_slices", True)):
        arm = arms[name]
        assert arm["completed"] is True
        assert arm["failure_code"] is None
        assert arm["profiling_run_not_for_timing"] is True
        assert arm["timing_claim"] is False
        assert arm["turns_requested"] == 30 and arm["turns_completed"] == 30
        assert arm["boundaries_requested"] == [3, 30]
        assert arm["boundaries_observed"] == [3, 30]
        counts = arm["counts_distinct"]
        assert counts["provider_request_count"] == 30
        assert counts["server_response_count"] == 30
        assert counts["matched_completion_response_count"] == 30
        assert counts["observed_output_marker_count"] == 30
        assert counts["extra_provider_request_count"] == 0
        assert arm["counts_ok"] is True
        assert arm["close"] == {
            "method": "exit_command",
            "clean": True,
            "exit_status": 0,
            "signal": None,
        }
        ws = arm["workspace"]
        assert ws["disposable_root_removed"] is True
        assert ws["raw_snapshot_files_deleted"] == 2
        assert ws["raw_snapshot_files_remaining"] == 0
        assert ws["raw_snapshots_deleted_before_root_removal"] is True
        assert ws["trusted_folder_persisted"] is False
        assert ws["workdir_unchanged"] is True
        ps = arm["process_selection"]
        assert ps["exec_path_child_verified"] is True
        assert ps["terminal_child_is_exec_path_child"] is True
        assert ps["launcher_not_armed"] is True
        assert ps["terminal_child_armed"] is True
        assert ps["terminal_child_exec_matches_pinned_engine"] is True
        assert ps["launcher_exec_matches_pinned_engine"] is True
        assert ps["no_external_debug_port"] is True
        pv = arm["slice_probe_verification"]
        assert pv["flag_applied_in_child"] is True
        assert pv["launcher_role_verified"] is True
        assert pv["terminal_child_role_verified"] is True
        assert pv["terminal_child_ppid_matches_launcher"] is True
        assert pv["launcher_flag_present"] is expected_flag
        assert pv["terminal_child_flag_present"] is expected_flag
        assert pv["launcher_proc_cmdline_flag_present"] is expected_flag
        assert pv["terminal_child_proc_cmdline_flag_present"] is expected_flag
        assert pv["expected_flag_required"] is expected_flag
        assert pv["launcher_string_slices_mode"] == ("disabled" if expected_flag else "default")
        assert pv["terminal_child_string_slices_mode"] == ("disabled" if expected_flag else "default")
        assert "--no-string-slices" in pv["terminal_child_proc_cmdline_option_names"] if expected_flag else True
        assert pv["v8_version"] == arms["default"]["slice_probe_verification"]["v8_version"]
        assert len(arm["snapshots"]) == 2
        for snap, turn in zip(arm["snapshots"], (3, 30)):
            assert snap["boundary_turn"] == turn
            assert snap["raw_snapshot_deleted_after_parse"] is True
            assert snap["snapshot_file_mode_private"] is True
            assert snap["snapshot_bytes"] > 0
            hs = snap["hook_stats"]
            assert hs["pid_matches_terminal_child"] is True
            assert hs["ok"] is True
            assert hs["get_heap_statistics_called"] is True
            assert hs["write_heap_snapshot_called"] is True
            assert hs["before"]["used_heap_size"] > 0
            assert hs["after"]["used_heap_size"] > 0
            assert snap["heap_analysis"]["parser"] == "j12-heap-parser-v1"
            assert snap["slice_metrics"]["parser"] == "j12-slice-metrics-v1"
            assert snap["slice_metrics"]["boundary_turn"] == turn
            assert snap["slice_metrics"]["sliced_string_nodes"] > 0
            assert snap["slice_metrics"]["sliced_parent_only_retained_by_slice_edges_shallow_bytes"] > 0

    assert arms["no_string_slices"]["workspace"]["raw_snapshot_bytes_deleted"] > 0
    assert arms["default"]["workspace"]["raw_snapshot_bytes_deleted"] > 0

    comps = report["comparisons"]
    assert [c["boundary_turn"] for c in comps] == [3, 30]
    for comp in comps:
        assert comp["slice_removal_effect"] == "sliced_string_nodes_not_removed"
        assert comp["slice_nodes_removed"] is False
        assert comp["derived_sliced_fragments_removed"] is False
        assert comp["large_parents_released_signal"] is False
        ratio = comp["large_parent_leaf_shallow_retained_ratio"]
        assert ratio is not None and ratio > 0.5
        assert comp["default"]["slice_metrics_sliced_string_nodes"] > 0
        assert comp["no_string_slices"]["slice_metrics_sliced_string_nodes"] > 0
        assert comp["sliced_string_node_remaining_fraction"] > 0.8
        assert comp["no_string_slices"]["slice_metrics_sliced_string_nodes"] != 0
        assert comp["default"]["slice_metrics_large_parent_slice_node_count"] > 0
        assert comp["no_string_slices"]["slice_metrics_large_parent_slice_node_count"] > 0
        assert comp["delta_no_string_slices_minus_default"]["hook_used_heap_after_bytes"] == comp["used_heap_after_gc_delta_bytes"]
        assert comp["delta_no_string_slices_minus_default"]["heap_self_size_total_bytes"] == comp["heap_self_size_total_delta_bytes"]
        assert comp["delta_no_string_slices_minus_default"]["node_type_string_shallow_bytes"] == comp["string_node_shallow_delta_bytes"]
        assert "parent_only_slice_retained_shallow_delta_bytes" in comp

    parity = report["visible_response_parity"]
    assert parity["matching_visible_responses"] is True
    assert parity["default_visible_markers_ok"] == 30
    assert parity["no_slices_visible_markers_ok"] == 30
    assert parity["visible_marker_sequences_equal"] is True
    assert parity["request_marker_sequences_equal"] is True
    assert parity["response_byte_sequences_equal"] is True
    assert parity["response_bytes_sequence_sha256_default"] == parity["response_bytes_sequence_sha256_no_slices"]

    concl = report["conclusion"]
    assert concl["flag_applied_in_default_child"] is True
    assert concl["flag_applied_in_no_string_slices_child"] is True
    assert concl["direct_control_flag_effect"] == "no_observable_sliced_string_removal_or_copy"
    assert concl["direct_control_sliced_nodes_unchanged"] is True
    assert concl["direct_control_user_slices_retained_default"] == 4
    assert concl["direct_control_user_slices_retained_no_string_slices"] == 4
    assert concl["default_sliced_string_nodes_present"] is True
    assert concl["live_sliced_string_nodes_removed"] is False
    assert concl["large_parents_retained_not_released"] is True
    assert concl["data_copied_instead_of_parent_release"] is False
    assert "did not remove" in concl["summary"]
    assert "not attributable to slice removal" in concl["summary"]

    controls = report["controls"]
    for key in (
        "flag_capability_verified",
        "flag_applied_in_default_child",
        "flag_applied_in_no_string_slices_child",
        "launcher_and_exec_path_child_probed",
        "exec_path_child_selection_verified_both_arms",
        "no_external_debug_port_both_arms",
        "direct_control_completed_and_cleaned",
        "direct_control_no_slice_removal_effect",
        "matching_visible_responses",
        "raw_snapshots_deleted_and_roots_removed",
        "memory_guard_enforced",
        "original_evidence_intact",
        "pinned_package_unchanged",
        "hooks_unchanged",
        "sibling_pty_engine24_unchanged",
        "network_loopback_only",
        "report_sanitized_aggregates_only",
    ):
        assert controls[key] is True, key
    assert controls["slice_nodes_removed_in_child_snapshot"] is False
    assert [p for p in HERE.rglob("*.heapsnapshot") if p.is_file()] == []
    print("PASS stored_slice_report_flag_verification_parity_controls_cleanup")


def main() -> int:
    tmp = Path(tempfile.mkdtemp(prefix="ozma-j12-slice-test-", dir="/tmp/opencode"))
    os.chmod(tmp, 0o700)
    try:
        test_flag_capability()
        test_slice_parser_fixture(tmp)
        test_probe_hook_opt_in(tmp)
        test_stored_slice_report()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
        assert not tmp.exists()
        assert [p for p in HERE.rglob("*.heapsnapshot") if p.is_file()] == []
    print("ALL_SLICE_TESTS_PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
