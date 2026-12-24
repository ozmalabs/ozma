#!/usr/bin/env python3
"""Automated controls and stored-report checks for the J12 heap study."""

from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.dont_write_bytecode = True

HERE = Path(__file__).resolve().parent
NEWER = HERE.parents[1] / "session" / "newer"
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
if str(NEWER) not in sys.path:
    sys.path.insert(0, str(NEWER))

import run_heap  # noqa: E402

FORBIDDEN = run_heap.FORBIDDEN_REPORT_SUBSTRINGS
RESULTS = HERE / "results"
REPORT = RESULTS / "j12_heap_report.json"


def assert_no_forbidden(value, context="value") -> None:
    run_heap.sanitize_report_value(value)


def run_parser(parser_bin: Path, snapshot_path: Path, turn: int = 7) -> subprocess.CompletedProcess:
    return subprocess.run(
        [str(parser_bin), "--snapshot", str(snapshot_path), "--turn", str(turn)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=120,
    )


def make_fixture_snapshot(path: Path) -> None:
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
    strings = [
        "",
        "(GC roots)",
        "holder",
        "text",
        "content",
        "```ts\nconst record_7_0 = {name:\"sample\", count:0};\n" + ("x" * 1200),
        "\x1b[34mconst\x1b[39m record_7_1 = {name:\"sample\", count:13};",
        "CTXMARK_0007 generate a sample",
        "(sliced string)",
        "background non synthetic string",
        "(concatenated string)",
        "parent",
        "first",
    ]
    node_fields = ["type", "name", "id", "self_size", "edge_count", "detachedness"]
    edge_fields = ["type", "name_or_index", "to_node"]
    F = len(node_fields)
    synthetic = 9
    array = 1
    string = 2
    obj = 3
    sliced = 11
    concatenated = 10
    nodes_spec = [
        # (type, name_idx, self_size, edges[(type_idx, name_or_index, target_node_idx)])
        (synthetic, 0, 0, [(1, 0, 1)]),  # root
        (synthetic, 1, 0, [(1, 0, 2)]),  # GC roots
        (obj, 0, 100, [(2, 2, 3), (2, 3, 7), (2, 4, 6), (6, 0, 6)]),  # holder, text, content, weak
        (array, 0, 48, [(1, 0, 4), (1, 1, 5), (1, 2, 8), (1, 3, 9), (1, 4, 10)]),
        (string, 5, 2000, []),  # raw long a
        (string, 5, 2000, []),  # raw long b
        (string, 6, 300, []),  # syntax leaf
        (string, 7, 48, []),  # prompt 1
        (string, 7, 48, []),  # prompt 2
        (sliced, 8, 32, [(3, 11, 4)]),  # sliced parent -> raw a
        (concatenated, 10, 32, [(3, 12, 6)]),  # concat first -> syntax leaf
        (array, 0, 40, [(1, 0, 12)]),  # background array -> background string
        (string, 9, 500, []),  # background string
    ]
    nodes: list[int] = []
    edges: list[int] = []
    next_id = 1
    for type_idx, name_idx, self_size, node_edges in nodes_spec:
        nodes.extend([type_idx, name_idx, next_id, self_size, len(node_edges), 0])
        next_id += 2
        for et_idx, name_or_index, target in node_edges:
            edges.extend([et_idx, name_or_index, target * F])
    snapshot = {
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
    path.write_text(json.dumps(snapshot), encoding="utf-8")


def test_parser_fixture(parser_bin: Path, tmp: Path) -> None:
    snapshot = tmp / "fixture.heapsnapshot"
    make_fixture_snapshot(snapshot)
    proc = run_parser(parser_bin, snapshot, 7)
    assert proc.returncode == 0, proc.stderr
    out = json.loads(proc.stdout)
    assert_no_forbidden(out)
    assert out["boundary_turn"] == 7
    cats = out["attribution_categories_disjoint"]
    assert cats["strings"]["node_count"] == 4
    assert cats["strings"]["shallow_bytes"] == 4096
    assert cats["syntax_rows"]["node_count"] == 3
    assert cats["syntax_rows"]["shallow_bytes"] == 364
    assert cats["arrays"]["node_count"] == 1
    assert cats["arrays"]["shallow_bytes"] == 48
    assert cats["other"]["node_count"] == 3
    assert cats["other"]["shallow_bytes"] == 100
    syn = out["synthetic_detection"]
    assert syn["leaf_string_node_count"] == 5
    assert syn["leaf_string_shallow_bytes"] == 4396
    assert syn["leaf_truncated_node_count"] == 2
    assert syn["marker_family_node_counts"]["row_identifier_pattern"] == 3
    assert syn["marker_family_node_counts"]["prompt_marker_pattern"] == 2
    assert syn["marker_family_node_counts"]["reply_marker_pattern"] == 0
    derived = out["synthetic_attribution"]["derived_string_fragments"]
    assert derived["node_count"] == 2
    assert derived["shallow_bytes"] == 64
    assert derived["retains_synthetic_parent"] is True
    roles = out["synthetic_attribution"]["direct_parent_object_roles"]
    assert roles["message_content_holder"]["unique_parent_count"] == 1
    assert roles["message_content_holder"]["unique_parent_shallow_bytes"] == 100
    dedup = out["dedup_potential"]
    classes = dedup["classes"]
    exact = classes["exact_duplicate_untruncated"]
    assert exact["group_count"] == 1 and exact["node_count"] == 2
    assert exact["extra_copies_upper_bound"] == 1
    assert exact["extra_copy_shallow_bytes_upper_bound"] == 48
    possible = classes["possible_duplicate_truncated_unverified"]
    assert possible["group_count"] == 1 and possible["node_count"] == 2
    assert possible["extra_copies_upper_bound"] == 1
    assert possible["extra_copy_shallow_bytes_upper_bound"] == 2000
    assert dedup["truncated_nodes"]["node_count"] == 2
    assert dedup["truncated_nodes"]["shallow_bytes"] == 4000
    assert dedup["untruncated_nodes"]["node_count"] == 3
    assert dedup["validated_memory_savings"] is False
    chains = out["retention_chains"]
    assert chains["reachable_leaf_string_count"] == 5
    assert chains["unreachable_leaf_string_count"] == 0
    assert chains["depth"]["count"] == 5 and chains["depth"]["max"] == 4
    assert len(chains["top_chain_shapes"]) >= 1
    assert out["heap_overview"]["edges_to_synthetic_weak_count"] == 1
    assert out["ownership_limitations"]["native_backing_ownership_established"] is False
    assert out["ownership_limitations"]["stop_reason_code"] == "native_backing_ownership_not_established"
    # Negative parser controls: malformed JSON and invalid schema must fail nonzero.
    bad = tmp / "bad.heapsnapshot"
    bad.write_text("{not json", encoding="utf-8")
    assert run_parser(parser_bin, bad, 7).returncode != 0
    bad.write_text(json.dumps({"snapshot": {"meta": {}}, "nodes": [], "edges": []}), encoding="utf-8")
    assert run_parser(parser_bin, bad, 7).returncode != 0
    print("PASS parser_fixture attribution_dedup_retention_sanitization_negative")


def wait_file(path: Path, timeout: float = 10.0) -> bool:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if path.exists():
            return True
        time.sleep(0.05)
    return path.exists()


def cleanup_proc_tree(proc: subprocess.Popen) -> None:
    try:
        import psutil

        try:
            root = psutil.Process(proc.pid)
            for child in root.children(recursive=True):
                try:
                    child.kill()
                except psutil.Error:
                    pass
        except psutil.Error:
            pass
    finally:
        try:
            proc.kill()
        except OSError:
            pass
        try:
            proc.wait(timeout=5)
        except Exception:
            pass


def write_wrapper_fixture(base: Path) -> Path:
    base.mkdir(parents=True, mode=0o700)
    loader = base / "npm-loader.js"
    loader.write_text(
        "const {spawn} = require('node:child_process');\n"
        "const path = require('node:path');\n"
        "const child = spawn(process.execPath, [...process.execArgv, path.join(__dirname, 'index.js')], {\n"
        "  stdio: 'inherit',\n"
        "  env: {...process.env, COPILOT_RUN_APP: '1', COPILOT_LOADER_PID: String(process.pid)},\n"
        "});\n"
        "for (const sig of ['SIGINT', 'SIGTERM']) process.on(sig, () => { try { child.kill(sig); } catch {} });\n"
        "child.on('exit', (code, sig) => process.exit(sig ? 128 : (code ?? 0)));\n",
        encoding="utf-8",
    )
    index = base / "index.js"
    index.write_text("setInterval(() => {}, 1000);\n", encoding="utf-8")
    os.chmod(loader, 0o600)
    os.chmod(index, 0o600)
    return loader


def spawn_wrapper(engine: Path, hook: Path, loader: Path, control: Path, env_extra: dict) -> subprocess.Popen:
    home = control.parent / "home"
    tmp = control.parent / "tmp"
    home.mkdir(exist_ok=True, mode=0o700)
    tmp.mkdir(exist_ok=True, mode=0o700)
    env = {
        "HOME": str(home),
        "TMPDIR": str(tmp),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "J12_HEAP_PROFILE": "1",
        "J12_CONTROL_DIR": str(control),
        "J12_MAX_HEAP_BYTES": str(run_heap.HOOK_MAX_HEAP_BYTES),
        "J12_MAX_RSS_BYTES": str(run_heap.HOOK_MAX_RSS_BYTES),
        "J12_MAX_SNAPSHOT_BYTES": str(run_heap.HOOK_MAX_SNAPSHOT_BYTES),
    }
    env.update(env_extra)
    return subprocess.Popen(
        [str(engine), "--require", str(hook), str(loader)],
        cwd=str(control.parent),
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def test_hook_controls(engine: Path, hook: Path, parser_bin: Path, tmp: Path) -> None:
    fixture = tmp / "hook_fixture"
    loader = write_wrapper_fixture(fixture / "app")
    control = fixture / "control"
    control.mkdir(mode=0o700)
    proc = spawn_wrapper(engine, hook, loader, control, {})
    target_pid = None
    try:
        assert wait_file(control / "target_identity.json", 10)
        assert wait_file(control / "loader_identity.json", 5)
        loader_id = json.loads((control / "loader_identity.json").read_text())
        target_id = json.loads((control / "target_identity.json").read_text())
        pid_file = json.loads((control / "loader.pid.json").read_text())
        target_pid = int(target_id["pid"])
        assert loader_id["role"] == "launcher" and loader_id["armed"] is False
        assert target_id["role"] == "terminal_child" and target_id["armed"] is True
        assert pid_file["pid"] == proc.pid
        assert target_id["ppid"] == proc.pid and target_pid != proc.pid
        assert target_id["exec_basename"] == "ozma-js"
        assert not (control / "snapshots").exists()
        assert (control.stat().st_mode & 0o777) == 0o700
        trigger = control / "trigger.json"
        trigger.write_text(json.dumps({"turn": 3}) + "\n", encoding="utf-8")
        os.chmod(trigger, 0o600)
        os.kill(target_pid, signal.SIGUSR2)
        assert wait_file(control / "done_turn_3.json", 15)
        done = json.loads((control / "done_turn_3.json").read_text())
        stats = json.loads((control / "stats_turn_3.json").read_text())
        snap = control / "snapshots" / "snap_turn_3.heapsnapshot"
        assert done["ok"] is True and done["pid"] == target_pid
        assert stats["pid"] == target_pid
        assert stats["get_heap_statistics_called"] is True
        assert stats["write_heap_snapshot_called"] is True
        assert stats["before"]["used_heap_size"] > 0
        assert stats["after"]["used_heap_size"] > 0
        assert snap.is_file() and snap.stat().st_size > 0
        assert (snap.stat().st_mode & 0o777) == 0o600
        # Real tiny snapshot should parse and contain no synthetic workload leaks.
        parsed = run_parser(parser_bin, snap, 3)
        assert parsed.returncode == 0, parsed.stderr
        parsed_json = json.loads(parsed.stdout)
        assert_no_forbidden(parsed_json)
        assert parsed_json["synthetic_detection"]["leaf_string_node_count"] == 0
        assert parsed_json["attribution_categories_disjoint"]["strings"]["shallow_bytes"] == 0
    finally:
        cleanup_proc_tree(proc)
        if target_pid:
            try:
                import psutil

                if psutil.pid_exists(target_pid):
                    psutil.Process(target_pid).kill()
            except Exception:
                pass

    # Memory guard control: tiny heap cap aborts before snapshot write.
    guard_fixture = tmp / "guard_fixture"
    loader2 = write_wrapper_fixture(guard_fixture / "app")
    control2 = guard_fixture / "control"
    control2.mkdir(mode=0o700)
    proc2 = spawn_wrapper(
        engine, hook, loader2, control2, {"J12_MAX_HEAP_BYTES": "1"}
    )
    target_pid2 = None
    try:
        assert wait_file(control2 / "target_identity.json", 10)
        target_id2 = json.loads((control2 / "target_identity.json").read_text())
        target_pid2 = int(target_id2["pid"])
        trigger = control2 / "trigger.json"
        trigger.write_text(json.dumps({"turn": 5}) + "\n", encoding="utf-8")
        os.chmod(trigger, 0o600)
        os.kill(target_pid2, signal.SIGUSR2)
        assert wait_file(control2 / "done_turn_5.json", 15)
        done = json.loads((control2 / "done_turn_5.json").read_text())
        stats = json.loads((control2 / "stats_turn_5.json").read_text())
        assert done["ok"] is False and done["error_code"] == "memory_guard_aborted"
        assert stats["ok"] is False and stats["guard_triggered"] is True
        assert stats["get_heap_statistics_called"] is True
        assert stats["write_heap_snapshot_called"] is False
        assert not (control2 / "snapshots" / "snap_turn_5.heapsnapshot").exists()
        assert stats["before"]["used_heap_size"] > 1
    finally:
        cleanup_proc_tree(proc2)
        if target_pid2:
            try:
                import psutil

                if psutil.pid_exists(target_pid2):
                    psutil.Process(target_pid2).kill()
            except Exception:
                pass

    # Opt-in controls: no profile env, no --require, wrong process role.
    for name, with_require, with_profile, wrong_role in (
        ("no_env", True, False, False),
        ("no_require", False, True, False),
        ("wrong_role", True, True, True),
    ):
        ctrl = tmp / f"optin_{name}"
        ctrl.mkdir(mode=0o700)
        script = tmp / "other_script.js"
        script.write_text("setTimeout(() => {}, 30);\n", encoding="utf-8")
        env = {
            "HOME": str(tmp / "home"),
            "TMPDIR": str(tmp / "tmp"),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "J12_CONTROL_DIR": str(ctrl),
        }
        if with_profile:
            env["J12_HEAP_PROFILE"] = "1"
        cmd = [str(engine)]
        if with_require:
            cmd.extend(["--require", str(hook)])
        if wrong_role:
            cmd.append(str(script))
        else:
            cmd.extend(["-e", "setTimeout(() => {}, 30);"])
        (tmp / "home").mkdir(exist_ok=True, mode=0o700)
        (tmp / "tmp").mkdir(exist_ok=True, mode=0o700)
        res = subprocess.run(
            cmd,
            env=env,
            cwd=str(tmp),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=20,
        )
        assert res.returncode == 0
        assert not any(p.is_file() for p in ctrl.rglob("*"))
    print("PASS hook_process_selection_snapshot_guard_opt_in")


def test_stored_report() -> None:
    assert REPORT.is_file(), "stored sanitized report is missing"
    raw_text = REPORT.read_text(encoding="utf-8")
    for token in FORBIDDEN:
        assert token not in raw_text, f"forbidden token in report text"
    report = json.loads(raw_text)
    assert_no_forbidden(report)
    assert report["schema"] == 1
    assert report["status"] == "completed" and report["completed"] is True
    assert report["failure_code"] is None
    assert report["profiling_run_not_for_timing"] is True
    assert report["timing_claim"] is False
    assert report["no_live_release_claim"] is True
    assert report["turns_requested"] == 30 and report["turns_completed"] == 30
    assert report["boundaries_requested"] == [3, 30]
    assert report["boundaries_observed"] == [3, 30]
    counts = report["counts_distinct"]
    assert counts["provider_request_count"] == 30
    assert counts["server_response_count"] == 30
    assert counts["matched_completion_response_count"] == 30
    assert counts["observed_output_marker_count"] == 30
    assert counts["extra_provider_request_count"] == 0
    assert report["counts_ok"] is True
    assert report["close"] == {
        "method": "exit_command",
        "clean": True,
        "exit_status": 0,
        "signal": None,
    }
    ws = report["workspace"]
    assert ws["disposable_root_removed"] is True
    assert ws["raw_snapshot_files_deleted"] == 2
    assert ws["raw_snapshot_files_remaining"] == 0
    assert ws["raw_snapshots_deleted_before_root_removal"] is True
    assert ws["trusted_folder_persisted"] is False
    assert ws["workdir_unchanged"] is True
    assert ws["session_only_folder_confirmation"] is True
    assert report["package"]["unchanged"] is True
    assert report["package"]["optional_native_package_present"] is False
    assert report["profile_hook"]["explicit_require_option"] is True
    assert report["profile_hook"]["ambient_node_options_used"] is False
    assert report["profile_hook"]["unchanged"] is True
    assert report["profile_hook"]["uses_node_v8_getHeapStatistics"] is True
    assert report["profile_hook"]["uses_node_v8_writeHeapSnapshot"] is True
    assert report["profile_hook"]["inspector_debug_port_opened"] is False
    ps = report["process_selection"]
    assert ps["exec_path_child_verified"] is True
    assert ps["terminal_child_armed"] is True and ps["launcher_armed"] is False
    assert ps["terminal_child_is_exec_path_child"] is True
    assert ps["terminal_child_exec_matches_pinned_engine"] is True
    assert ps["launcher_exec_matches_pinned_engine"] is True
    assert ps["terminal_child_ppid_is_launcher"] is True
    assert ps["no_external_debug_port"] is True
    assert ps["inspector_flags_present"] is False
    pre = report["preflight_controls"]
    assert pre["all_opt_in_controls_ok"] is True
    for key in (
        "hook_inert_without_profile_env",
        "ambient_hook_absent_without_require",
        "hook_ignores_wrong_process_role",
    ):
        assert pre[key]["hook_inert"] is True and pre[key]["exited_zero"] is True
        assert pre[key]["control_files_created"] == 0
    mg = report["memory_guard"]
    assert mg["enabled"] is True and mg["triggered"] is False
    assert mg["guard_aborts_snapshot_before_write"] is True
    assert len(report["snapshots"]) == 2
    for snap, turn in zip(report["snapshots"], (3, 30)):
        assert snap["boundary_turn"] == turn
        assert snap["raw_snapshot_deleted_after_parse"] is True
        assert snap["snapshot_file_mode_private"] is True
        assert snap["snapshot_bytes"] > 0
        hs = snap["hook_stats"]
        assert hs["turn"] == turn
        assert hs["pid_matches_terminal_child"] is True
        assert hs["ok"] is True
        assert hs["get_heap_statistics_called"] is True
        assert hs["write_heap_snapshot_called"] is True
        assert hs["before"]["used_heap_size"] > 0
        assert hs["after"]["used_heap_size"] > 0
        pm_before = snap["process_memory_before_snapshot"]
        roles = pm_before["roles"]
        assert roles["launcher"]["process_count"] >= 1
        assert roles["terminal_child"]["process_count"] >= 1
        assert roles["launcher"]["pss_kib"] > 0
        assert roles["terminal_child"]["pss_kib"] > 0
        assert roles["terminal_child"]["pss_kib"] > roles["launcher"]["pss_kib"]
        assert pm_before["tree"]["pss_kib"] >= roles["terminal_child"]["pss_kib"]
        ha = snap["heap_analysis"]
        assert ha["parser"] == "j12-heap-parser-v1"
        assert ha["boundary_turn"] == turn
        cats = ha["attribution_categories_disjoint"]
        assert set(cats) == {"strings", "arrays", "syntax_rows", "other"}
        assert all(cats[k]["node_count"] > 0 for k in cats)
        assert cats["strings"]["shallow_bytes"] > 0
        assert cats["syntax_rows"]["shallow_bytes"] > 0
        assert ha["synthetic_detection"]["leaf_string_node_count"] > 0
        assert ha["synthetic_detection"]["leaf_string_shallow_bytes"] > 0
        assert ha["synthetic_detection"]["leaf_truncated_node_count"] > 0
        derived = ha["synthetic_attribution"]["derived_string_fragments"]
        assert derived["node_count"] > 0 and derived["shallow_bytes"] > 0
        assert derived["retains_synthetic_parent"] is True
        assert ha["attribution_categories_disjoint"]["syntax_rows"]["node_count"] >= derived["node_count"]
        chains = ha["retention_chains"]
        assert chains["reachable_leaf_string_count"] > 0
        assert chains["unreachable_leaf_string_count"] == 0
        assert chains["depth"]["max"] >= chains["depth"]["min"]
        assert len(chains["top_chain_shapes"]) >= 1
        for shape in chains["top_chain_shapes"]:
            assert "root >" in shape["shape"]
            for token in FORBIDDEN:
                assert token not in shape["shape"]
        dedup = ha["dedup_potential"]
        assert dedup["validated_memory_savings"] is False
        assert set(dedup["classes"]) == {
            "exact_duplicate_untruncated",
            "possible_duplicate_truncated_unverified",
            "unique_singleton_untruncated",
            "unique_singleton_truncated_unverified",
        }
        assert dedup["snapshot_string_cap_chars"] == 1024
        assert dedup["observed_extra_copy_shallow_bytes_upper_bound"] > 0
        own = ha["ownership_limitations"]
        assert own["native_backing_ownership_established"] is False
        assert own["stop_reason_code"] == "native_backing_ownership_not_established"
        assert own["live_js_objects_cannot_be_evicted"] is True
        assert own["shadow_copy_is_not_memory_saving"] is True
        assert own["launcher_process_separate"] is True
        assert own["shared_file_backed_pages_excluded"] is True
        assert own["profiling_perturbs_heap_and_is_not_timing"] is True
    controls = report["controls"]
    for key in (
        "exec_path_child_selection_verified",
        "terminal_child_not_launcher",
        "target_pid_matches_all_snapshot_stats",
        "controlled_turn_boundaries_only",
        "no_forbidden_flags_or_debug_port",
        "raw_snapshots_deleted_and_root_removed",
        "profile_run_not_for_timing",
        "parent_tree_pss_guard_enforced",
        "report_sanitized_aggregates_only",
        "pinned_package_unchanged",
        "pinned_engine_unchanged",
        "sibling_pty_engine24_unchanged",
        "network_loopback_only",
        "clean_exit_and_exact_markers",
    ):
        assert controls[key] is True, key
    assert report["network"]["interfaces"] == ["lo"]
    assert report["network"]["external_connect"] == "denied"
    assert report["network"]["default_route_present"] is False
    assert report["credentials"] == {
        "github_token_env": False,
        "provider_api_key_env": False,
        "provider_bearer_token_env": False,
    }
    assert report["tool_grants"] == []
    # Raw snapshots must not exist under this study directory.
    leftovers = [p for p in HERE.rglob("*.heapsnapshot") if p.is_file()]
    assert leftovers == [], "raw heap snapshot left behind"
    print("PASS stored_report_sanitized_controls_no_raw_snapshots")


def main() -> int:
    parser_bin = run_heap.build_parser(run_heap.PARSER_BIN)
    engine = run_heap.DEFAULT_ENGINE24.resolve(strict=True)
    tmp = Path(tempfile.mkdtemp(prefix="ozma-j12-test-", dir="/tmp/opencode"))
    os.chmod(tmp, 0o700)
    try:
        test_parser_fixture(parser_bin, tmp)
        test_hook_controls(engine, run_heap.HOOK, parser_bin, tmp)
        test_stored_report()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
        assert not tmp.exists()
        leftovers = [p for p in HERE.rglob("*.heapsnapshot") if p.is_file()]
        assert leftovers == []
    print("ALL_TESTS_PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
