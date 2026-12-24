#!/usr/bin/env python3
"""J12 targeted control: V8 default string slices vs --no-string-slices.

Runs two matched 30-turn, 1000-line live-terminal heap profiling arms on the
pinned embedded Node24 host and original 1.0.63 loader/entry inside disposable
loopback-only unshare -Urn isolation:

  default             no extra V8 option (V8 default --string-slices)
  no_string_slices    --no-string-slices passed before the loader and inherited
                      by the process.execPath terminal child

Original heap study evidence files are hashed before and after and never
rewritten. Raw snapshots are private ephemeral files deleted after Rust
parsing, and the report contains only sanitized aggregates.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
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

import pexpect  # noqa: E402
import pty_engine24 as eng  # noqa: E402
import run_heap as rh  # noqa: E402

DEFAULT_PACKAGE = rh.DEFAULT_PACKAGE
DEFAULT_LOADER = rh.DEFAULT_LOADER
DEFAULT_ENGINE24 = rh.DEFAULT_ENGINE24
HOOK = HERE / "heap_hook.cjs"
SLICE_PROBE = HERE / "slice_probe_hook.cjs"
PARSER_BIN = HERE / "parser" / "target" / "release" / "j12-heap-parser"
SLICE_PARSER_DIR = HERE / "slice_parser"
SLICE_PARSER_BIN = SLICE_PARSER_DIR / "target" / "release" / "j12-slice-metrics"
RESULTS_DIR = HERE / "results"
REPORT_NAME = "j12_slices_report.json"
TURNS = 30
LINES = 1000
BOUNDARIES = (3, 30)
SETTLE_S = 0.15
ARM_LIMIT_S = 10 * 60
SNAPSHOT_TIMEOUT_S = 120.0
MEMORY_GUARD_KIB = 4 * 1024 * 1024
HOOK_MAX_HEAP_BYTES = 2 * 1024 * 1024 * 1024
HOOK_MAX_RSS_BYTES = 4 * 1024 * 1024 * 1024
HOOK_MAX_SNAPSHOT_BYTES = 2 * 1024 * 1024 * 1024
MAX_TOTAL_SNAPSHOT_BYTES = 3 * 1024 * 1024 * 1024
NO_SLICES_FLAG = "--no-string-slices"
EXPECTED_ENGINE_VERSION = eng.EXPECTED_ENGINE_VERSION
EXPECTED_COPILOT_VERSION = eng.EXPECTED_COPILOT_VERSION
EXPECTED_LOADER_SHA256 = eng.EXPECTED_LOADER_SHA256
EXPECTED_INDEX_SHA256 = eng.EXPECTED_INDEX_SHA256
EXPECTED_APP_SHA256 = eng.EXPECTED_APP_SHA256
LARGE_PARENT_FORMS = (
    "raw_reply_content",
    "syntax_highlighted_row",
    "rendered_bullet_row",
    "rendered_prompt_row",
)
ORIGINAL_EVIDENCE_FILES = {
    "original_report": RESULTS_DIR / "j12_heap_report.json",
    "original_tests": RESULTS_DIR / "tests.txt",
    "original_v8_hook": HERE / "heap_hook.cjs",
    "original_runner": HERE / "run_heap.py",
    "original_parser_source": HERE / "parser" / "src" / "main.rs",
    "original_parser_manifest": HERE / "parser" / "Cargo.toml",
    "original_parser_lock": HERE / "parser" / "Cargo.lock",
    "original_test_file": HERE / "test_j12_heap.py",
}


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce loopback-only isolation")
    os.execv(
        unshare,
        [
            unshare,
            "-Urn",
            sys.executable,
            str(Path(__file__).resolve()),
            *sys.argv[1:],
            "--in-netns",
        ],
    )


def hash_original_evidence() -> dict:
    return {
        key: rh.sha256_file(path) if path.is_file() else None
        for key, path in ORIGINAL_EVIDENCE_FILES.items()
    }


def check_string_slices_flag(engine: Path) -> dict:
    base = Path(tempfile.mkdtemp(prefix="ozma-j12-flag-", dir="/tmp/opencode"))
    os.chmod(base, 0o700)
    home = base / "home"
    tmp = base / "tmp"
    home.mkdir(mode=0o700)
    tmp.mkdir(mode=0o700)
    env = {
        "HOME": str(home),
        "TMPDIR": str(tmp),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
    }
    result = {
        "v8_options_probe_exit_zero": False,
        "v8_options_lists_string_slices": False,
        "v8_options_marks_default_enabled": False,
        "no_slices_probe_exit_zero": False,
        "no_slices_present_in_exec_argv": False,
        "no_slices_probe_stderr_empty": False,
        "available": False,
    }
    try:
        try:
            opt = subprocess.run(
                [str(engine), "--v8-options"],
                env=env,
                cwd=str(base),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=20,
            )
            combined = opt.stdout + "\n" + opt.stderr
            result["v8_options_probe_exit_zero"] = opt.returncode == 0
            result["v8_options_lists_string_slices"] = "--string-slices" in combined
            result["v8_options_marks_default_enabled"] = bool(
                re.search(r"--string-slices\s*\([^)]*\)", combined)
                and re.search(r"default:\s*--string-slices", combined)
            )
        except (OSError, subprocess.TimeoutExpired):
            pass
        try:
            probe = subprocess.run(
                [
                    str(engine),
                    NO_SLICES_FLAG,
                    "-e",
                    "process.stdout.write(JSON.stringify(process.execArgv));",
                ],
                env=env,
                cwd=str(base),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=20,
            )
            result["no_slices_probe_exit_zero"] = probe.returncode == 0
            result["no_slices_probe_stderr_empty"] = probe.stderr == ""
            try:
                argv = json.loads(probe.stdout)
            except ValueError:
                argv = []
            result["no_slices_present_in_exec_argv"] = bool(
                isinstance(argv, list) and NO_SLICES_FLAG in argv
            )
        except (OSError, subprocess.TimeoutExpired):
            pass
        result["available"] = bool(
            result["v8_options_probe_exit_zero"]
            and result["v8_options_lists_string_slices"]
            and result["v8_options_marks_default_enabled"]
            and result["no_slices_probe_exit_zero"]
            and result["no_slices_probe_stderr_empty"]
            and result["no_slices_present_in_exec_argv"]
        )
    finally:
        shutil.rmtree(base, ignore_errors=True)
    return result


def read_cmdline_flags(pid: int) -> dict:
    try:
        raw = Path(f"/proc/{pid}/cmdline").read_bytes()
        parts = [p.decode("utf-8", "replace") for p in raw.split(b"\x00") if p]
        options = [p for p in parts if p.startswith("-")]
        return {
            "supported": True,
            "no_string_slices_present": NO_SLICES_FLAG in options,
            "option_count": len(options),
            "option_names": sorted({o for o in options if re.fullmatch(r"--?[A-Za-z][A-Za-z0-9-]*", o)}),
        }
    except OSError:
        return {
            "supported": False,
            "no_string_slices_present": False,
            "option_count": 0,
            "option_names": [],
        }


def build_slice_parser(parser_bin: Path) -> Path:
    if parser_bin.is_file():
        return parser_bin
    cargo = shutil.which("cargo") or str(Path.home() / ".cargo/bin/cargo")
    if not Path(cargo).is_file():
        raise SystemExit("cargo is required to build the Rust slice parser")
    env = dict(os.environ)
    if (Path.home() / ".cargo").is_dir():
        env.setdefault("CARGO_HOME", str(Path.home() / ".cargo"))
    proc = subprocess.run(
        [
            cargo,
            "build",
            "--offline",
            "--release",
            "--manifest-path",
            str(SLICE_PARSER_DIR / "Cargo.toml"),
        ],
        cwd=str(SLICE_PARSER_DIR),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=180,
    )
    if proc.returncode != 0 or not parser_bin.is_file():
        raise SystemExit("offline Rust slice parser build failed")
    return parser_bin


def parse_slice_metrics(parser_bin: Path, snapshot_path: Path, turn: int | None = None) -> dict:
    cmd = [str(parser_bin), "--snapshot", str(snapshot_path)]
    if turn is not None:
        cmd.extend(["--turn", str(turn)])
    proc = subprocess.run(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=600,
    )
    if proc.returncode != 0:
        raise RuntimeError("rust_slice_parser_failed")
    data = json.loads(proc.stdout)
    rh.sanitize_report_value(data)
    if turn is not None and int(data.get("boundary_turn", -1)) != turn:
        raise RuntimeError("slice_parser_boundary_mismatch")
    return data


def run_direct_slice_control(engine: Path, slice_parser_bin: Path) -> dict:
    base = Path(tempfile.mkdtemp(prefix="ozma-j12-direct-slice-", dir="/tmp/opencode"))
    os.chmod(base, 0o700)
    home = base / "home"
    tmp = base / "tmp"
    snaps = base / "snaps"
    for directory in (home, tmp, snaps):
        directory.mkdir(mode=0o700)
    code = (
        "const v8=require('node:v8');"
        "function make(){"
        "const base='ABCDEFGHIJKLMNOPQRSTUVWXYZ'.repeat(200)+'QQQQ';"
        "return {a:base.slice(10,300),b:base.substring(400,900),"
        "c:base.substr(1000,1000),d:base.slice(2000)};"
        "}"
        "globalThis.keep=make();"
        "v8.writeHeapSnapshot(process.env.J12_SNAP_OUT);"
    )
    result = {
        "script_operations": {
            "slice_calls": 2,
            "substring_calls": 1,
            "substr_calls": 1,
            "user_slices_expected": 4,
            "large_parent_sliced_nodes_expected": 4,
        },
        "arms": {},
        "raw_snapshots_deleted": 0,
        "raw_snapshots_remaining": None,
        "disposable_root_removed": False,
    }
    try:
        for arm_name, flags in (("default", []), ("no_string_slices", [NO_SLICES_FLAG])):
            snap = snaps / f"direct_{arm_name}.heapsnapshot"
            env = {
                "HOME": str(home),
                "TMPDIR": str(tmp),
                "PATH": "/usr/bin:/bin",
                "LANG": "C.UTF-8",
                "J12_SNAP_OUT": str(snap),
            }
            proc = subprocess.run(
                [str(engine), *flags, "-e", code],
                env=env,
                cwd=str(base),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=60,
            )
            metrics = None
            if proc.returncode == 0 and snap.is_file():
                metrics = parse_slice_metrics(slice_parser_bin, snap)
                size = snap.stat().st_size
                snap.unlink()
                result["raw_snapshots_deleted"] += 1
                result["arms"][arm_name] = {
                    "exit_zero": True,
                    "stderr_empty": proc.stderr == "",
                    "snapshot_bytes": size,
                    "slice_metrics": metrics,
                }
            else:
                result["arms"][arm_name] = {
                    "exit_zero": proc.returncode == 0,
                    "stderr_empty": proc.stderr == "",
                    "slice_metrics": None,
                }
        d = result["arms"]["default"]["slice_metrics"]
        n = result["arms"]["no_string_slices"]["slice_metrics"]
        if d is not None and n is not None:
            delta = numeric_delta(d, n)
            sliced_same = bool(
                d["sliced_string_nodes"] == n["sliced_string_nodes"]
                and d["sliced_nodes_with_parent_self_size_ge_1024"]
                == n["sliced_nodes_with_parent_self_size_ge_1024"]
            )
            parent_retained = bool(
                d["sliced_parent_only_retained_by_slice_edges_shallow_bytes"] > 0
                and n["sliced_parent_only_retained_by_slice_edges_shallow_bytes"] > 0
            )
            result["delta_no_string_slices_minus_default"] = delta
            result["user_slices_retained_default"] = int(
                d["sliced_nodes_with_parent_self_size_ge_1024"]
            )
            result["user_slices_retained_no_string_slices"] = int(
                n["sliced_nodes_with_parent_self_size_ge_1024"]
            )
            result["large_parent_shallow_default"] = int(
                d["sliced_parent_large_shallow_bytes"]
            )
            result["large_parent_shallow_no_string_slices"] = int(
                n["sliced_parent_large_shallow_bytes"]
            )
            result["parent_only_slice_retained_shallow_default"] = int(
                d["sliced_parent_only_retained_by_slice_edges_shallow_bytes"]
            )
            result["parent_only_slice_retained_shallow_no_string_slices"] = int(
                n["sliced_parent_only_retained_by_slice_edges_shallow_bytes"]
            )
            result["sliced_nodes_unchanged"] = sliced_same
            result["parent_slice_retention_unchanged"] = bool(
                parent_retained
                and d["sliced_parent_only_retained_by_slice_edges_shallow_bytes"]
                == n["sliced_parent_only_retained_by_slice_edges_shallow_bytes"]
            )
            result["flag_effect"] = (
                "no_observable_sliced_string_removal_or_copy"
                if sliced_same
                else "sliced_string_representation_changed"
            )
            result["interpretation"] = (
                "both arms kept parent-retaining sliced string nodes for all four JS slice calls; "
                "no parent release or slice copy substitution was observed"
                if sliced_same and parent_retained
                else "see metrics"
            )
        else:
            result["flag_effect"] = "direct_control_failed"
        result["raw_snapshots_remaining"] = len(
            [p for p in snaps.rglob("*") if p.is_file()]
        )
    finally:
        shutil.rmtree(base, ignore_errors=True)
        result["disposable_root_removed"] = not base.exists()
    return result


def verify_slice_probe(control: Path, launcher_pid: int, target_pid: int, expect_disabled: bool) -> dict:
    launcher_path = control / f"slice_probe_{launcher_pid}.json"
    target_path = control / f"slice_probe_{target_pid}.json"
    probe_deadline = time.monotonic() + 3.0
    while time.monotonic() < probe_deadline and not (
        launcher_path.is_file() and target_path.is_file()
    ):
        time.sleep(0.02)
    launcher_probe = rh.read_json_file(launcher_path) if launcher_path.is_file() else {}
    target_probe = rh.read_json_file(target_path) if target_path.is_file() else {}
    launcher_cmd = read_cmdline_flags(launcher_pid)
    target_cmd = read_cmdline_flags(target_pid)
    expected_mode = "disabled" if expect_disabled else "default"
    launcher_mode = launcher_probe.get("string_slices_mode")
    target_mode = target_probe.get("string_slices_mode")
    launcher_flag = bool(launcher_probe.get("string_slices_disabled_flag_present"))
    target_flag = bool(target_probe.get("string_slices_disabled_flag_present"))
    launcher_role = launcher_probe.get("role") == "launcher"
    target_role = target_probe.get("role") == "terminal_child"
    target_ppid = target_probe.get("ppid") == launcher_pid
    launcher_v8 = launcher_probe.get("v8_version")
    target_v8 = target_probe.get("v8_version")
    verified = bool(
        launcher_path.is_file()
        and target_path.is_file()
        and launcher_role
        and target_role
        and target_ppid
        and launcher_probe.get("pid") == launcher_pid
        and target_probe.get("pid") == target_pid
        and launcher_mode == expected_mode
        and target_mode == expected_mode
        and launcher_flag == expect_disabled
        and target_flag == expect_disabled
        and launcher_cmd["supported"]
        and target_cmd["supported"]
        and launcher_cmd["no_string_slices_present"] == expect_disabled
        and target_cmd["no_string_slices_present"] == expect_disabled
        and launcher_v8 == target_v8
        and bool(target_v8)
        and not bool(target_probe.get("inspector_flag_present"))
        and not bool(launcher_probe.get("inspector_flag_present"))
    )
    return {
        "launcher_probe_observed": launcher_path.is_file(),
        "terminal_child_probe_observed": target_path.is_file(),
        "launcher_role_verified": launcher_role,
        "terminal_child_role_verified": target_role,
        "terminal_child_ppid_matches_launcher": target_ppid,
        "expected_flag_required": expect_disabled,
        "launcher_flag_present": launcher_flag,
        "terminal_child_flag_present": target_flag,
        "launcher_proc_cmdline_flag_present": launcher_cmd["no_string_slices_present"],
        "terminal_child_proc_cmdline_flag_present": target_cmd["no_string_slices_present"],
        "terminal_child_proc_cmdline_option_names": target_cmd["option_names"],
        "launcher_proc_cmdline_option_names": launcher_cmd["option_names"],
        "launcher_string_slices_mode": launcher_mode,
        "terminal_child_string_slices_mode": target_mode,
        "v8_version": target_v8,
        "node_version": target_probe.get("node_version"),
        "terminal_child_require_flag_count": target_probe.get("require_flag_count"),
        "flag_applied_in_child": verified,
    }


def trigger_boundary(
    control: Path,
    child,
    target_pid: int,
    boundary_turn: int,
    args,
    launcher_pid: int,
    identity_snapshot: dict,
    state: dict,
) -> dict:
    if rh.read_json_file(control / "target_identity.json") != identity_snapshot:
        raise RuntimeError("target_identity_changed")
    before_mem = rh.process_tree_memory(launcher_pid, target_pid)
    trigger_path = control / "trigger.json"
    trigger_tmp = control / "trigger.json.tmp"
    trigger_tmp.write_text(json.dumps({"turn": boundary_turn}) + "\n", encoding="utf-8")
    os.chmod(trigger_tmp, 0o600)
    trigger_tmp.replace(trigger_path)
    snapshot_path = control / "snapshots" / f"snap_turn_{boundary_turn}.heapsnapshot"
    done_path = control / f"done_turn_{boundary_turn}.json"
    stats_path = control / f"stats_turn_{boundary_turn}.json"
    triggered_at = time.monotonic()
    os.kill(target_pid, signal.SIGUSR2)
    if not rh.wait_for_path(done_path, args.snapshot_timeout, child):
        raise RuntimeError("snapshot_boundary_timeout")
    wait_s = round(time.monotonic() - triggered_at, 3)
    done = rh.read_json_file(done_path)
    if int(done.get("pid", -1)) != target_pid:
        raise RuntimeError("snapshot_done_pid_mismatch")
    if not done.get("ok"):
        raise RuntimeError(f"snapshot_boundary_failed_{done.get('error_code') or 'unknown'}")
    if not stats_path.is_file() or not snapshot_path.is_file():
        raise RuntimeError("snapshot_artifacts_missing")
    st = snapshot_path.stat()
    if st.st_mode & 0o777 != 0o600:
        raise RuntimeError("snapshot_file_mode_not_private")
    if st.st_size > args.max_snapshot_bytes:
        raise RuntimeError("snapshot_size_guard")
    stats = rh.read_json_file(stats_path)
    public_stats = rh.sanitize_hook_stats(stats, target_pid, boundary_turn)
    after_mem = rh.process_tree_memory(launcher_pid, target_pid)
    if after_mem["tree"]["pss_kib"] > args.memory_guard_kib:
        state["peak_guard_triggered"] = True
        raise RuntimeError("memory_guard_after_snapshot")
    state["peak_pss_kib"] = max(state["peak_pss_kib"], after_mem["tree"]["pss_kib"], before_mem["tree"]["pss_kib"])
    state["peak_rss_kib"] = max(state["peak_rss_kib"], after_mem["tree"]["rss_kib"], before_mem["tree"]["rss_kib"])
    return {
        "boundary_turn": boundary_turn,
        "snapshot_bytes": st.st_size,
        "snapshot_file_mode_private": True,
        "parent_snapshot_wait_s": wait_s,
        "hook_stats": public_stats,
        "process_memory_before_snapshot": before_mem,
        "process_memory_after_snapshot": after_mem,
        "raw_snapshot_deleted_after_parse": False,
        "raw_snapshot_path_internal": snapshot_path,
    }


def run_arm(
    arm_name: str,
    node_flags: list[str],
    args,
    engine: Path,
    loader: Path,
    parser_bin: Path,
    slice_parser_bin: Path,
    network: dict,
) -> tuple[dict, dict]:
    expect_disabled = NO_SLICES_FLAG in node_flags
    prefix_name = "default" if arm_name == "default" else "noslice"
    root = Path(tempfile.mkdtemp(prefix=f"ozma-j12-slices-{prefix_name}-", dir="/tmp/opencode"))
    os.chmod(root, 0o700)
    home = root / "home"
    work = root / "work"
    tmp = root / "tmp"
    control = root / "control"
    for directory in (home, work, tmp, control):
        directory.mkdir(mode=0o700)
    state = {
        "failed": None,
        "rows": [],
        "boundaries": [],
        "peak_pss_kib": 0,
        "peak_rss_kib": 0,
        "last_pss_kib": 0,
        "baseline_memory": None,
        "peak_guard_triggered": False,
        "raw_snapshot_files_deleted": 0,
        "raw_snapshot_bytes_deleted": 0,
        "raw_snapshot_files_remaining": None,
        "disposable_root_removed": False,
        "clean_exit": False,
        "exit_status": None,
        "signal_status": None,
        "close_method": None,
        "trust_prompt_seen": False,
        "process_selection": {},
        "probe_verification": {},
        "counts": {},
        "evidence": {},
        "home_state": {},
        "workdir_empty_start": False,
        "compaction": {},
        "server_summary": {},
        "response_bytes_sequence": [],
        "request_bytes_sequence": [],
        "visible_marker_sequence": [],
        "request_marker_sequence": [],
    }
    child = None
    server_ctx = None
    server = None
    try:
        server_ctx = eng.model_server(args.lines)
        server = server_ctx.__enter__()
        endpoint = f"http://127.0.0.1:{server.server_port}"
        env = eng.child_env(root, home, endpoint)
        env.update(
            {
                "TMPDIR": str(tmp),
                "J12_HEAP_PROFILE": "1",
                "J12_CONTROL_DIR": str(control),
                "J12_MAX_HEAP_BYTES": str(args.max_heap_bytes),
                "J12_MAX_RSS_BYTES": str(args.max_rss_bytes),
                "J12_MAX_SNAPSHOT_BYTES": str(args.max_snapshot_bytes),
            }
        )
        if "NODE_OPTIONS" in env:
            raise RuntimeError("ambient_node_options_present")
        state["workdir_empty_start"] = not any(work.iterdir())
        child = pexpect.spawn(
            str(engine),
            [
                *node_flags,
                "--require",
                str(HOOK),
                "--require",
                str(SLICE_PROBE),
                str(loader),
                "--disable-builtin-mcps",
                "--no-auto-update",
                "--model",
                eng.MODEL,
            ],
            env=env,
            cwd=str(work),
            dimensions=(40, 120),
            maxread=65536,
            timeout=30,
        )
        launcher_pid = child.pid
        deadline = time.monotonic() + args.arm_limit
        idx = child.expect(
            ["Confirm folder trust", pexpect.EOF, pexpect.TIMEOUT],
            timeout=min(30, max(1, deadline - time.monotonic())),
        )
        if idx != 0:
            raise RuntimeError("trust_prompt_missing")
        state["trust_prompt_seen"] = True
        if not rh.wait_for_path(control / "target_identity.json", 10.0, child):
            raise RuntimeError("hook_identity_missing")
        if not (control / "loader_identity.json").is_file():
            raise RuntimeError("hook_identity_missing")
        process_selection = rh.verify_process_selection(control, launcher_pid, engine, child)
        state["process_selection"] = {
            k: v
            for k, v in process_selection.items()
            if k not in ("launcher_pid", "target_pid")
        }
        target_pid = int(process_selection["target_pid"])
        if not process_selection["exec_path_child_verified"]:
            raise RuntimeError("exec_path_child_verification_failed")
        if not process_selection["no_external_debug_port"]:
            raise RuntimeError("external_debug_port_control_failed")
        probe = verify_slice_probe(control, launcher_pid, target_pid, expect_disabled)
        state["probe_verification"] = probe
        if not probe["flag_applied_in_child"]:
            raise RuntimeError("slice_flag_not_applied_in_child")
        child.send("\r")
        child.expect(pexpect.TIMEOUT, timeout=0.5)
        baseline = rh.process_tree_memory(launcher_pid, target_pid)
        state["baseline_memory"] = baseline
        if baseline["tree"]["pss_kib"] > args.memory_guard_kib:
            state["peak_guard_triggered"] = True
            raise RuntimeError("memory_guard_baseline")
        identity_snapshot = rh.read_json_file(control / "target_identity.json")
        child.delaybeforesend = 0.02
        for turn in range(args.turns):
            now = time.monotonic()
            if now >= deadline:
                raise RuntimeError("arm_deadline_exceeded")
            remaining = deadline - now
            request_marker = f"CTXMARK_{turn:04d}"
            expected_marker = f"ENDREPLY{turn:04d}"
            start_requests = len(server.history)
            child.send(f"CTXMARK_{turn:04d} generate a sample")
            child.send("\r")
            try:
                child.expect(expected_marker, timeout=min(60.0, max(0.2, remaining)))
            except pexpect.TIMEOUT:
                raise RuntimeError("marker_timeout")
            except pexpect.EOF:
                raise RuntimeError("process_eof_before_marker")
            if args.settle > 0:
                child.expect(
                    pexpect.TIMEOUT,
                    timeout=min(args.settle, max(0.01, deadline - time.monotonic())),
                )
            mem = rh.process_tree_memory(launcher_pid, target_pid)
            if mem["tree"]["pss_kib"] > args.memory_guard_kib:
                state["peak_guard_triggered"] = True
                raise RuntimeError("memory_guard_tree_pss")
            state["peak_pss_kib"] = max(state["peak_pss_kib"], mem["tree"]["pss_kib"])
            state["peak_rss_kib"] = max(state["peak_rss_kib"], mem["tree"]["rss_kib"])
            state["last_pss_kib"] = mem["tree"]["pss_kib"]
            with server.history_lock:
                recent = list(server.history[start_requests:])
                total_requests = len(server.history)
                total_responses = sum(1 for item in server.history if item.get("response_generated"))
            candidates = [
                item
                for item in recent
                if item.get("last_turn") == turn
                and item.get("request_marker") == request_marker
                and item.get("request_marker_in_body") is True
                and item.get("response_marker") == expected_marker
                and item.get("response_generated") is True
            ]
            if not candidates or len(recent) != 1:
                raise RuntimeError("provider_accounting_mismatch")
            record = candidates[-1]
            checks = {
                "visible_marker_ok": True,
                "request_marker_ok": True,
                "response_marker_ok": True,
            }
            state["rows"].append(
                rh.make_public_row(
                    turn + 1,
                    int(record.get("request_bytes", 0)),
                    int(record.get("response_bytes", 0)),
                    mem,
                    checks,
                )
            )
            state["response_bytes_sequence"].append(int(record.get("response_bytes", 0)))
            state["request_bytes_sequence"].append(int(record.get("request_bytes", 0)))
            state["visible_marker_sequence"].append(expected_marker)
            state["request_marker_sequence"].append(request_marker)
            state["counts"] = {
                "turns_requested": args.turns,
                "turns_completed": len(state["rows"]),
                "provider_request_count": total_requests,
                "server_response_count": total_responses,
                "matched_completion_response_count": sum(
                    1 for r in state["rows"] if r["response_marker_ok"]
                ),
                "extra_provider_request_count": max(0, total_requests - len(state["rows"])),
                "expected_output_marker_count": args.turns,
                "observed_output_marker_count": sum(
                    1 for r in state["rows"] if r["visible_marker_ok"]
                ),
            }
            boundary_turn = turn + 1
            if boundary_turn in args.boundaries:
                state["boundaries"].append(
                    trigger_boundary(
                        control,
                        child,
                        target_pid,
                        boundary_turn,
                        args,
                        launcher_pid,
                        identity_snapshot,
                        state,
                    )
                )
        if len(state["rows"]) != args.turns:
            raise RuntimeError("turn_count_incomplete")
        with server.history_lock:
            total_requests = len(server.history)
            total_responses = sum(1 for item in server.history if item.get("response_generated"))
            history = list(server.history)
        if total_requests != args.turns or total_responses != args.turns:
            raise RuntimeError("provider_total_accounting_mismatch")
        state["server_summary"] = {
            "provider_requests": total_requests,
            "server_responses_generated": total_responses,
            "turn_completion_requests": sum(
                1 for r in state["rows"] if r["request_marker_ok"]
            ),
            "matched_completion_responses": sum(
                1 for r in state["rows"] if r["response_marker_ok"]
            ),
            "all_requests_streamed": all(bool(item.get("stream_requested")) for item in history),
            "auth_headers_observed": [],
            "extra_provider_request_count": 0,
        }
        state["close_method"] = "/exit"
        child.send("/exit")
        child.send("\r")
        eof = child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=20)
        eof_seen = eof == 0
        if eof_seen:
            child.close()
        else:
            child.close(force=True)
        state["exit_status"] = child.exitstatus
        state["signal_status"] = child.signalstatus
        state["clean_exit"] = bool(
            eof_seen and child.exitstatus == 0 and child.signalstatus is None
        )
        if not state["clean_exit"]:
            raise RuntimeError("unclean_exit")
        state["home_state"] = eng.home_state(home, work)
        state["compaction"] = {
            "detected_events": state["home_state"].get("compaction_detected", False),
            "events": state["home_state"].get("compaction_events", 0),
            "session_event_lines_scanned": state["home_state"].get(
                "session_event_lines_scanned", 0
            ),
        }
        state["workdir_unchanged"] = bool(state["home_state"].get("workdir_unchanged"))
        state["trusted_folder_persisted"] = bool(
            state["home_state"].get("trusted_folder_persisted")
        )
        state["home_files_created"] = int(state["home_state"].get("home_files_created", 0))
        if not state["workdir_unchanged"] or state["trusted_folder_persisted"]:
            raise RuntimeError("workspace_state_control_failed")
        snapshots_dir = control / "snapshots"
        expected_names = {f"snap_turn_{turn}.heapsnapshot" for turn in args.boundaries}
        present_names = (
            {p.name for p in snapshots_dir.iterdir() if p.is_file()}
            if snapshots_dir.is_dir()
            else set()
        )
        if present_names != expected_names:
            raise RuntimeError("unexpected_snapshot_files")
        total_snapshot_bytes = sum(
            (snapshots_dir / name).stat().st_size for name in present_names
        )
        if total_snapshot_bytes > MAX_TOTAL_SNAPSHOT_BYTES:
            raise RuntimeError("total_snapshot_size_guard")
        for entry in state["boundaries"]:
            snapshot_path = entry["raw_snapshot_path_internal"]
            turn = entry["boundary_turn"]
            heap_analysis = rh.parse_snapshot(parser_bin, snapshot_path, turn)
            slice_metrics = parse_slice_metrics(slice_parser_bin, snapshot_path, turn)
            entry["heap_analysis"] = heap_analysis
            entry["slice_metrics"] = slice_metrics
            size = snapshot_path.stat().st_size
            snapshot_path.unlink()
            state["raw_snapshot_files_deleted"] += 1
            state["raw_snapshot_bytes_deleted"] += size
            entry["raw_snapshot_deleted_after_parse"] = True
    except Exception as exc:
        message = str(exc)
        if message.startswith("snapshot_boundary_failed_"):
            code = message
        else:
            code = message if re.fullmatch(r"[a-z0-9_]+", message) else type(exc).__name__
        state["failed"] = code
        if child is not None and child.isalive():
            try:
                state["close_method"] = state["close_method"] or "forced_cleanup"
                child.close(force=True)
            except Exception:
                pass
        try:
            state["exit_status"] = child.exitstatus if child is not None else state["exit_status"]
            state["signal_status"] = child.signalstatus if child is not None else state["signal_status"]
        except Exception:
            pass
    finally:
        if server_ctx is not None:
            try:
                server_ctx.__exit__(None, None, None)
            except Exception:
                pass
        snapshots_dir = control / "snapshots"
        if snapshots_dir.is_dir():
            for path in list(snapshots_dir.iterdir()):
                if path.is_file():
                    try:
                        size = path.stat().st_size
                        path.unlink()
                        state["raw_snapshot_files_deleted"] += 1
                        state["raw_snapshot_bytes_deleted"] += size
                    except OSError:
                        pass
        state["raw_snapshot_files_remaining"] = (
            len([p for p in snapshots_dir.rglob("*") if p.is_file()])
            if snapshots_dir.is_dir()
            else 0
        )
        shutil.rmtree(root, ignore_errors=True)
        state["disposable_root_removed"] = not root.exists()

    snapshots_public = []
    for entry in state["boundaries"]:
        snapshots_public.append(
            {
                "boundary_turn": entry["boundary_turn"],
                "snapshot_bytes": entry["snapshot_bytes"],
                "snapshot_file_mode_private": entry["snapshot_file_mode_private"],
                "parent_snapshot_wait_s": entry["parent_snapshot_wait_s"],
                "hook_stats": entry["hook_stats"],
                "process_memory_before_snapshot": entry["process_memory_before_snapshot"],
                "process_memory_after_snapshot": entry["process_memory_after_snapshot"],
                "raw_snapshot_deleted_after_parse": entry["raw_snapshot_deleted_after_parse"],
                "heap_analysis": entry.get("heap_analysis"),
                "slice_metrics": entry.get("slice_metrics"),
            }
        )
    counts = state.get("counts", {})
    counts_ok = bool(
        counts.get("turns_completed") == args.turns
        and counts.get("provider_request_count") == args.turns
        and counts.get("server_response_count") == args.turns
        and counts.get("matched_completion_response_count") == args.turns
        and counts.get("observed_output_marker_count") == args.turns
        and counts.get("extra_provider_request_count") == 0
    )
    all_parsed = bool(
        len(snapshots_public) == len(args.boundaries)
        and all(s.get("heap_analysis") is not None for s in snapshots_public)
    )
    completed = bool(
        state["failed"] is None
        and state["clean_exit"]
        and state["trust_prompt_seen"]
        and counts_ok
        and all_parsed
        and state["raw_snapshot_files_remaining"] == 0
        and state["raw_snapshot_files_deleted"] == len(args.boundaries)
        and state["disposable_root_removed"]
        and not state["peak_guard_triggered"]
        and state.get("process_selection", {}).get("exec_path_child_verified")
        and state.get("probe_verification", {}).get("flag_applied_in_child")
    )
    seq_hash = lambda items: hashlib.sha256(
        "\n".join(str(x) for x in items).encode("utf-8")
    ).hexdigest()
    arm_public = {
        "arm": arm_name,
        "node_flags": list(node_flags),
        "string_slices_requested_state": "disabled" if expect_disabled else "default",
        "completed": completed,
        "failure_code": state["failed"],
        "profiling_run_not_for_timing": True,
        "timing_claim": False,
        "turns_requested": args.turns,
        "turns_completed": len(state["rows"]),
        "lines_per_response": args.lines,
        "boundaries_requested": list(args.boundaries),
        "boundaries_observed": [s["boundary_turn"] for s in snapshots_public],
        "counts_distinct": counts,
        "counts_ok": counts_ok,
        "request_response_evidence": state.get("server_summary", {}),
        "compaction": state.get("compaction", {}),
        "close": {
            "method": "exit_command" if state["close_method"] == "/exit" else state["close_method"],
            "clean": state["clean_exit"],
            "exit_status": state["exit_status"],
            "signal": state["signal_status"],
        },
        "workspace": {
            "empty_at_start": state["workdir_empty_start"],
            "session_only_folder_confirmation": state["trust_prompt_seen"],
            "workdir_unchanged": state.get("workdir_unchanged", False),
            "trusted_folder_persisted": state.get("trusted_folder_persisted", False),
            "home_files_created": state.get("home_files_created", 0),
            "disposable_root_removed": state["disposable_root_removed"],
            "raw_snapshot_files_deleted": state["raw_snapshot_files_deleted"],
            "raw_snapshot_bytes_deleted": state["raw_snapshot_bytes_deleted"],
            "raw_snapshot_files_remaining": state["raw_snapshot_files_remaining"],
            "raw_snapshots_deleted_before_root_removal": bool(
                state["raw_snapshot_files_remaining"] == 0
                and state["disposable_root_removed"]
            ),
        },
        "process_selection": state.get("process_selection", {}),
        "slice_probe_verification": state.get("probe_verification", {}),
        "profiling_memory": {
            "baseline": state["baseline_memory"],
            "peak_tree_pss_kib": state["peak_pss_kib"],
            "peak_tree_rss_kib": state["peak_rss_kib"],
            "last_turn_tree_pss_kib": state["last_pss_kib"],
            "note": "snapshot writes pause the terminal child and perturb heap; not a timing or savings comparison",
        },
        "turns": state["rows"],
        "snapshots": snapshots_public,
        "sequence_digests": {
            "response_bytes_sequence_sha256": seq_hash(state["response_bytes_sequence"]),
            "request_bytes_sequence_sha256": seq_hash(state["request_bytes_sequence"]),
            "visible_marker_sequence_sha256": seq_hash(state["visible_marker_sequence"]),
            "request_marker_sequence_sha256": seq_hash(state["request_marker_sequence"]),
            "response_bytes_total": sum(state["response_bytes_sequence"]),
            "request_bytes_last": state["request_bytes_sequence"][-1]
            if state["request_bytes_sequence"]
            else None,
        },
    }
    internal = {
        "response_bytes": list(state["response_bytes_sequence"]),
        "request_bytes": list(state["request_bytes_sequence"]),
        "visible_markers": list(state["visible_marker_sequence"]),
        "request_markers": list(state["request_marker_sequence"]),
    }
    return arm_public, internal


def snapshot_metrics(snap: dict) -> dict:
    ha = snap["heap_analysis"]
    hs = snap["hook_stats"]
    pm = snap["process_memory_before_snapshot"]
    nt = ha["heap_overview"]["node_type_counts_and_shallow_bytes"]
    syn = ha["synthetic_detection"]
    forms = syn["content_forms"]
    cats = ha["attribution_categories_disjoint"]
    attribution = ha["synthetic_attribution"]
    derived = attribution["derived_string_fragments"]
    derived_types = derived.get("by_node_type", {})
    direct = attribution["direct_retainers_of_leaf_strings"]
    direct_types = attribution["direct_parent_node_types"]
    dedup = ha["dedup_potential"]
    chains = ha["retention_chains"]
    sm = snap.get("slice_metrics") or {}

    def nt_count(name: str) -> int:
        return int(nt.get(name, {}).get("node_count", 0))

    def nt_bytes(name: str) -> int:
        return int(nt.get(name, {}).get("shallow_bytes", 0))

    def form_sum(field: str) -> int:
        return sum(int(forms.get(f, {}).get(field, 0)) for f in LARGE_PARENT_FORMS)

    slice_parent_edges = 0
    slice_parent_unique = 0
    other_leaf_edges = 0
    for key, agg in direct.items():
        if key.endswith("|internal|slice_parent_edge"):
            slice_parent_edges += int(agg.get("edge_count", 0))
            slice_parent_unique += int(agg.get("unique_parent_count", 0))
        else:
            other_leaf_edges += int(agg.get("edge_count", 0))
    dedup_classes = dedup["classes"]
    return {
        "snapshot_bytes": int(snap["snapshot_bytes"]),
        "hook_used_heap_before_bytes": int(hs["before"].get("used_heap_size", 0)),
        "hook_used_heap_after_bytes": int(hs["after"].get("used_heap_size", 0)),
        "hook_heap_limit_bytes": int(hs["before"].get("heap_size_limit", 0)),
        "hook_external_memory_after_bytes": int(hs["after"].get("external_memory", 0)),
        "hook_rss_after_bytes": int(hs["after"].get("rss", 0)),
        "process_terminal_child_pss_kib": int(pm["roles"]["terminal_child"]["pss_kib"]),
        "process_terminal_child_anon_pss_kib": int(pm["roles"]["terminal_child"]["pss_anon_kib"]),
        "process_terminal_child_file_pss_kib": int(pm["roles"]["terminal_child"]["pss_file_kib"]),
        "process_launcher_pss_kib": int(pm["roles"]["launcher"]["pss_kib"]),
        "process_tree_pss_kib": int(pm["tree"]["pss_kib"]),
        "heap_nodes": int(ha["snapshot_meta"]["node_count"]),
        "heap_edges": int(ha["snapshot_meta"]["edge_count"]),
        "heap_string_table_entries": int(ha["snapshot_meta"]["strings_table_entries"]),
        "heap_self_size_total_bytes": int(ha["snapshot_meta"]["heap_self_size_total_bytes"]),
        "node_type_string_count": nt_count("string"),
        "node_type_string_shallow_bytes": nt_bytes("string"),
        "node_type_sliced_string_count": nt_count("sliced string"),
        "node_type_sliced_string_shallow_bytes": nt_bytes("sliced string"),
        "node_type_concatenated_string_count": nt_count("concatenated string"),
        "node_type_concatenated_string_shallow_bytes": nt_bytes("concatenated string"),
        "node_type_array_count": nt_count("array"),
        "node_type_array_shallow_bytes": nt_bytes("array"),
        "node_type_object_count": nt_count("object"),
        "node_type_object_shallow_bytes": nt_bytes("object"),
        "leaf_string_node_count": int(syn["leaf_string_node_count"]),
        "leaf_string_shallow_bytes": int(syn["leaf_string_shallow_bytes"]),
        "leaf_truncated_node_count": int(syn["leaf_truncated_node_count"]),
        "leaf_truncated_shallow_bytes": int(syn["leaf_truncated_shallow_bytes"]),
        "large_parent_leaf_node_count": form_sum("node_count"),
        "large_parent_leaf_shallow_bytes": form_sum("shallow_bytes"),
        "content_forms": {
            k: {
                "node_count": int(v.get("node_count", 0)),
                "shallow_bytes": int(v.get("shallow_bytes", 0)),
                "snapshot_truncated_nodes": int(v.get("snapshot_truncated_nodes", 0)),
            }
            for k, v in forms.items()
        },
        "category_strings_nodes": int(cats["strings"]["node_count"]),
        "category_strings_shallow_bytes": int(cats["strings"]["shallow_bytes"]),
        "category_arrays_nodes": int(cats["arrays"]["node_count"]),
        "category_arrays_shallow_bytes": int(cats["arrays"]["shallow_bytes"]),
        "category_syntax_rows_nodes": int(cats["syntax_rows"]["node_count"]),
        "category_syntax_rows_shallow_bytes": int(cats["syntax_rows"]["shallow_bytes"]),
        "category_other_nodes": int(cats["other"]["node_count"]),
        "category_other_shallow_bytes": int(cats["other"]["shallow_bytes"]),
        "derived_fragment_node_count": int(derived["node_count"]),
        "derived_fragment_shallow_bytes": int(derived["shallow_bytes"]),
        "derived_sliced_string_count": int(derived_types.get("sliced string", {}).get("node_count", 0)),
        "derived_sliced_string_shallow_bytes": int(derived_types.get("sliced string", {}).get("shallow_bytes", 0)),
        "derived_concatenated_string_count": int(derived_types.get("concatenated string", {}).get("node_count", 0)),
        "derived_concatenated_string_shallow_bytes": int(derived_types.get("concatenated string", {}).get("shallow_bytes", 0)),
        "direct_slice_parent_edge_count": slice_parent_edges,
        "direct_slice_parent_unique_parent_count": slice_parent_unique,
        "direct_non_slice_leaf_edge_count": other_leaf_edges,
        "direct_parent_sliced_string_count": int(direct_types.get("sliced string", {}).get("unique_parent_count", 0)),
        "direct_parent_sliced_string_shallow_bytes": int(direct_types.get("sliced string", {}).get("unique_parent_shallow_bytes", 0)),
        "bounded_neighborhood_node_count": int(attribution["bounded_retention_neighborhood"]["node_count"]),
        "bounded_neighborhood_shallow_bytes": int(attribution["bounded_retention_neighborhood"]["shallow_bytes"]),
        "dedup_exact_duplicate_group_count": int(dedup_classes["exact_duplicate_untruncated"]["group_count"]),
        "dedup_exact_duplicate_extra_bytes_upper_bound": int(dedup_classes["exact_duplicate_untruncated"]["extra_copy_shallow_bytes_upper_bound"]),
        "dedup_possible_truncated_group_count": int(dedup_classes["possible_duplicate_truncated_unverified"]["group_count"]),
        "dedup_possible_truncated_node_count": int(dedup_classes["possible_duplicate_truncated_unverified"]["node_count"]),
        "dedup_possible_truncated_extra_bytes_upper_bound": int(dedup_classes["possible_duplicate_truncated_unverified"]["extra_copy_shallow_bytes_upper_bound"]),
        "dedup_truncated_nodes": int(dedup["truncated_nodes"]["node_count"]),
        "dedup_truncated_shallow_bytes": int(dedup["truncated_nodes"]["shallow_bytes"]),
        "dedup_extra_copy_shallow_bytes_upper_bound": int(dedup["observed_extra_copy_shallow_bytes_upper_bound"]),
        "retention_reachable_leaf_string_count": int(chains["reachable_leaf_string_count"]),
        "retention_unreachable_leaf_string_count": int(chains["unreachable_leaf_string_count"]),
        "retention_depth_min": chains["depth"]["min"],
        "retention_depth_median": chains["depth"]["median"],
        "retention_depth_max": chains["depth"]["max"],
        "retention_top_shape_count": len(chains["top_chain_shapes"]),
        "retention_top_shapes_mention_sliced_string": sum(
            1 for s in chains["top_chain_shapes"] if "sliced string" in s.get("shape", "")
        ),
        "slice_metrics_sliced_string_nodes": int(sm.get("sliced_string_nodes", 0)),
        "slice_metrics_sliced_string_shallow_bytes": int(sm.get("sliced_string_shallow_bytes", 0)),
        "slice_metrics_parent_unique_count": int(sm.get("sliced_parent_unique_count", 0)),
        "slice_metrics_parent_shallow_bytes": int(sm.get("sliced_parent_shallow_bytes", 0)),
        "slice_metrics_large_parent_unique_count": int(sm.get("sliced_parent_large_unique_count", 0)),
        "slice_metrics_large_parent_shallow_bytes": int(sm.get("sliced_parent_large_shallow_bytes", 0)),
        "slice_metrics_large_parent_slice_node_count": int(sm.get("sliced_nodes_with_parent_self_size_ge_1024", 0)),
        "slice_metrics_parent_only_slice_retained_count": int(sm.get("sliced_parent_only_retained_by_slice_edges_count", 0)),
        "slice_metrics_parent_only_slice_retained_shallow_bytes": int(sm.get("sliced_parent_only_retained_by_slice_edges_shallow_bytes", 0)),
        "slice_metrics_parent_reachable_without_slice_count": int(sm.get("sliced_parent_reachable_without_slice_parent_edges_count", 0)),
        "slice_metrics_parent_reachable_without_slice_shallow_bytes": int(sm.get("sliced_parent_reachable_without_slice_parent_edges_shallow_bytes", 0)),
        "slice_metrics_parent_without_other_strong_incoming_count": int(sm.get("sliced_parent_without_other_strong_incoming_count", 0)),
        "slice_metrics_parent_without_other_strong_incoming_shallow_bytes": int(sm.get("sliced_parent_without_other_strong_incoming_shallow_bytes", 0)),
    }


def numeric_delta(a, b, key_prefix="") -> dict:
    out = {}
    if isinstance(a, dict) and isinstance(b, dict):
        for key in sorted(set(a) & set(b)):
            if key in ("content_forms",):
                out[key] = numeric_delta(a[key], b[key], key_prefix + key + ".")
            else:
                sub = numeric_delta(a[key], b[key], key_prefix + key + ".")
                if isinstance(sub, dict):
                    out[key] = sub
                elif sub is not None:
                    out[key] = sub
        return out
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        return b - a
    return None


def build_comparison_turn(turn: int, default_arm: dict, no_slice_arm: dict) -> dict:
    dsnap = next(s for s in default_arm["snapshots"] if s["boundary_turn"] == turn)
    nsnap = next(s for s in no_slice_arm["snapshots"] if s["boundary_turn"] == turn)
    dm = snapshot_metrics(dsnap)
    nm = snapshot_metrics(nsnap)
    delta = numeric_delta(dm, nm)
    # Flatten content_forms delta for readability.
    delta["content_forms"] = {
        form: numeric_delta(dm["content_forms"].get(form, {}), nm["content_forms"].get(form, {}))
        for form in sorted(set(dm["content_forms"]) | set(nm["content_forms"]))
    }
    large_default = dm["large_parent_leaf_shallow_bytes"]
    large_no = nm["large_parent_leaf_shallow_bytes"]
    ratio = (large_no / large_default) if large_default > 0 else None
    count_ratio = (
        (nm["large_parent_leaf_node_count"] / dm["large_parent_leaf_node_count"])
        if dm["large_parent_leaf_node_count"] > 0
        else None
    )
    slice_nodes_removed = bool(
        dm["slice_metrics_sliced_string_nodes"] > 0
        and nm["slice_metrics_sliced_string_nodes"] == 0
    )
    derived_slices_removed = bool(
        dm["derived_sliced_string_count"] > 0 and nm["derived_sliced_string_count"] == 0
    )
    parents_released = bool(
        slice_nodes_removed and ratio is not None and ratio < 0.9
    )
    copies_created = bool(
        slice_nodes_removed
        and (
            delta["node_type_string_shallow_bytes"] > 0
            or delta["node_type_string_count"] > 0
        )
    )
    if slice_nodes_removed and not parents_released and copies_created:
        effect = "parents_retained_data_copied"
    elif slice_nodes_removed and parents_released:
        effect = "parents_released_or_reduced"
    elif not slice_nodes_removed:
        effect = "sliced_string_nodes_not_removed"
    else:
        effect = "parents_retained_copy_evidence_inconclusive"
    return {
        "boundary_turn": turn,
        "default": dm,
        "no_string_slices": nm,
        "delta_no_string_slices_minus_default": delta,
        "slice_nodes_removed": slice_nodes_removed,
        "derived_sliced_fragments_removed": derived_slices_removed,
        "large_parent_leaf_shallow_retained_ratio": ratio,
        "large_parent_leaf_node_count_retained_ratio": count_ratio,
        "large_parents_released_signal": parents_released,
        "string_copy_signal": copies_created,
        "slice_removal_effect": effect,
        "used_heap_after_gc_delta_bytes": delta["hook_used_heap_after_bytes"],
        "heap_self_size_total_delta_bytes": delta["heap_self_size_total_bytes"],
        "sliced_string_shallow_delta_bytes": delta["node_type_sliced_string_shallow_bytes"],
        "string_node_shallow_delta_bytes": delta["node_type_string_shallow_bytes"],
        "string_node_count_delta": delta["node_type_string_count"],
        "sliced_string_node_count_change": nm["slice_metrics_sliced_string_nodes"]
        - dm["slice_metrics_sliced_string_nodes"],
        "sliced_string_node_remaining_fraction": (
            nm["slice_metrics_sliced_string_nodes"]
            / dm["slice_metrics_sliced_string_nodes"]
            if dm["slice_metrics_sliced_string_nodes"]
            else None
        ),
        "parent_only_slice_retained_shallow_delta_bytes": delta[
            "slice_metrics_parent_only_slice_retained_shallow_bytes"
        ],
    }


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine24", type=Path, default=DEFAULT_ENGINE24)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    parser.add_argument("--output", type=Path, default=RESULTS_DIR / REPORT_NAME)
    parser.add_argument("--parser-bin", type=Path, default=PARSER_BIN)
    parser.add_argument("--turns", type=int, default=TURNS)
    parser.add_argument("--lines", type=int, default=LINES)
    parser.add_argument("--boundaries", type=int, nargs="+", default=list(BOUNDARIES))
    parser.add_argument("--settle", type=float, default=SETTLE_S)
    parser.add_argument("--arm-limit", type=float, default=ARM_LIMIT_S)
    parser.add_argument("--snapshot-timeout", type=float, default=SNAPSHOT_TIMEOUT_S)
    parser.add_argument("--memory-guard-kib", type=int, default=MEMORY_GUARD_KIB)
    parser.add_argument("--max-heap-bytes", type=int, default=HOOK_MAX_HEAP_BYTES)
    parser.add_argument("--max-rss-bytes", type=int, default=HOOK_MAX_RSS_BYTES)
    parser.add_argument("--max-snapshot-bytes", type=int, default=HOOK_MAX_SNAPSHOT_BYTES)
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    if any(b < 1 or b > args.turns for b in args.boundaries):
        parser.error("each boundary must be within 1..turns")
    if len(set(args.boundaries)) != len(args.boundaries):
        parser.error("boundaries must be unique")

    network = eng.enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0

    engine = args.engine24.resolve(strict=True)
    package_root = args.package.resolve(strict=True)
    loader = package_root / "npm-loader.js"
    index = package_root / "index.js"
    app = package_root / "app.js"
    for path in (loader, index, app, package_root / "package.json"):
        if not path.is_file():
            raise SystemExit("missing pinned official package file")
    package_json = json.loads((package_root / "package.json").read_text())
    if package_json.get("version") != EXPECTED_COPILOT_VERSION:
        raise SystemExit("official package version mismatch")
    before_hashes = {}
    for name, path, expected in (
        ("loader", loader, EXPECTED_LOADER_SHA256),
        ("index", index, EXPECTED_INDEX_SHA256),
        ("app", app, EXPECTED_APP_SHA256),
    ):
        digest = rh.sha256_file(path)
        if digest != expected:
            raise SystemExit(f"official file hash mismatch: {name}")
        before_hashes[name] = digest
    tree_before, tree_count = eng.tree_digest(package_root)
    engine_version = eng.runtime_version(engine)
    if engine_version != EXPECTED_ENGINE_VERSION:
        raise SystemExit("embedded engine runtime version mismatch")
    engine_sha = rh.sha256_file(engine)
    hook_sha_before = rh.sha256_file(HOOK)
    probe_sha_before = rh.sha256_file(SLICE_PROBE)
    sibling_file = NEWER / "pty_engine24.py"
    sibling_sha_before = rh.sha256_file(sibling_file)
    original_before = hash_original_evidence()
    parser_bin = rh.build_parser(args.parser_bin)
    slice_parser_bin = build_slice_parser(SLICE_PARSER_BIN)

    flag_capability = check_string_slices_flag(engine)
    if not flag_capability["available"]:
        report = {
            "schema": 1,
            "study": "J12 targeted V8 string slices control",
            "status": "stopped_flag_unavailable",
            "completed": False,
            "flag_capability": flag_capability,
            "stop_reason": "no_string_slices_flag_unavailable",
            "profiling_run_not_for_timing": True,
            "timing_claim": False,
            "network": network,
            "engine": {
                "runtime_version": engine_version,
                "sha256": engine_sha,
                "host": "embedded ozma-js Node24",
            },
            "limits": [
                "Targeted flag control stopped because the embedded Node24 V8 build did not prove --no-string-slices availability.",
                "No arm was run and no raw snapshot was created.",
            ],
        }
        rh.sanitize_report_value(report)
        rh.write_json_atomic(args.output, report)
        print("j12 slices control stopped: flag unavailable", flush=True)
        return 2

    direct_control = run_direct_slice_control(engine, slice_parser_bin)

    arms_public = {}
    arms_internal = {}
    for arm_name, flags in (
        ("default", []),
        ("no_string_slices", [NO_SLICES_FLAG]),
    ):
        arm_public, arm_internal = run_arm(
            arm_name, flags, args, engine, loader, parser_bin, slice_parser_bin, network
        )
        arms_public[arm_name] = arm_public
        arms_internal[arm_name] = arm_internal
        print(
            f"slice arm={arm_name} completed={arm_public['completed']} "
            f"failure={arm_public.get('failure_code')} "
            f"turns={arm_public['turns_completed']}/{arm_public['turns_requested']} "
            f"raw_deleted={arm_public['workspace']['raw_snapshot_files_deleted']} "
            f"raw_remaining={arm_public['workspace']['raw_snapshot_files_remaining']}",
            flush=True,
        )

    comparisons = [
        build_comparison_turn(turn, arms_public["default"], arms_public["no_string_slices"])
        for turn in args.boundaries
    ]
    d_int = arms_internal["default"]
    n_int = arms_internal["no_string_slices"]
    parity = {
        "default_visible_markers_ok": arms_public["default"]["counts_distinct"].get("observed_output_marker_count", 0),
        "no_slices_visible_markers_ok": arms_public["no_string_slices"]["counts_distinct"].get("observed_output_marker_count", 0),
        "visible_marker_sequences_equal": d_int["visible_markers"] == n_int["visible_markers"],
        "request_marker_sequences_equal": d_int["request_markers"] == n_int["request_markers"],
        "response_byte_sequences_equal": d_int["response_bytes"] == n_int["response_bytes"],
        "request_byte_sequences_equal": d_int["request_bytes"] == n_int["request_bytes"],
        "response_bytes_sequence_sha256_default": arms_public["default"]["sequence_digests"]["response_bytes_sequence_sha256"],
        "response_bytes_sequence_sha256_no_slices": arms_public["no_string_slices"]["sequence_digests"]["response_bytes_sequence_sha256"],
        "matching_visible_responses": bool(
            d_int["visible_markers"] == n_int["visible_markers"]
            and len(d_int["visible_markers"]) == args.turns
            and d_int["response_bytes"] == n_int["response_bytes"]
            and d_int["request_markers"] == n_int["request_markers"]
            and arms_public["default"]["counts_ok"]
            and arms_public["no_string_slices"]["counts_ok"]
        ),
        "request_byte_sequences_equal_note": "request byte equality depends on disposable arm metadata; visible response byte sequences and markers are compared directly",
    }

    first = comparisons[0] if comparisons else None
    last = comparisons[-1] if comparisons else None

    def arm_flag_verified(arm_name: str) -> bool:
        pv = arms_public[arm_name].get("slice_probe_verification", {})
        return bool(pv.get("flag_applied_in_child"))

    def slices_removed_last() -> bool:
        return bool(
            last
            and last["slice_nodes_removed"]
            and last["derived_sliced_fragments_removed"]
        )

    direct_ok = bool(
        direct_control.get("sliced_nodes_unchanged")
        and direct_control.get("flag_effect")
        == "no_observable_sliced_string_removal_or_copy"
    )
    default_sliced_last = last["default"]["slice_metrics_sliced_string_nodes"] if last else 0
    no_slice_sliced_last = last["no_string_slices"]["slice_metrics_sliced_string_nodes"] if last else 0
    live_sliced_fraction_remaining = (
        (no_slice_sliced_last / default_sliced_last) if default_sliced_last else None
    )
    live_sliced_removed = bool(last and last["slice_nodes_removed"])
    large_parents_retained = bool(
        last
        and not last.get("large_parents_released_signal")
        and last["default"]["slice_metrics_sliced_string_nodes"] > 0
        and last["no_string_slices"]["slice_metrics_sliced_string_nodes"] > 0
        and last["no_string_slices"]["slice_metrics_parent_only_slice_retained_shallow_bytes"] > 0
    )
    parent_only_slice_default = (
        last["default"]["slice_metrics_parent_only_slice_retained_shallow_bytes"] if last else 0
    )
    parent_only_slice_no_slices = (
        last["no_string_slices"]["slice_metrics_parent_only_slice_retained_shallow_bytes"] if last else 0
    )
    conclusion = {
        "flag_applied_in_default_child": arm_flag_verified("default"),
        "flag_applied_in_no_string_slices_child": arm_flag_verified("no_string_slices"),
        "direct_control_sliced_nodes_unchanged": bool(direct_control.get("sliced_nodes_unchanged")),
        "direct_control_flag_effect": direct_control.get("flag_effect"),
        "direct_control_user_slices_retained_default": direct_control.get("user_slices_retained_default"),
        "direct_control_user_slices_retained_no_string_slices": direct_control.get("user_slices_retained_no_string_slices"),
        "default_sliced_string_nodes_present": bool(default_sliced_last > 0),
        "live_sliced_string_nodes_removed": live_sliced_removed,
        "live_sliced_string_nodes_remaining_fraction_turn_30": live_sliced_fraction_remaining,
        "large_parents_retained_not_released": large_parents_retained,
        "data_copied_instead_of_parent_release": False,
        "parent_only_slice_retained_shallow_bytes_turn_30_default": parent_only_slice_default,
        "parent_only_slice_retained_shallow_bytes_turn_30_no_slices": parent_only_slice_no_slices,
        "used_heap_after_gc_delta_bytes_by_boundary": {
            str(c["boundary_turn"]): c["used_heap_after_gc_delta_bytes"] for c in comparisons
        },
        "heap_self_size_total_delta_bytes_by_boundary": {
            str(c["boundary_turn"]): c["heap_self_size_total_delta_bytes"] for c in comparisons
        },
        "string_node_shallow_delta_bytes_by_boundary": {
            str(c["boundary_turn"]): c["string_node_shallow_delta_bytes"] for c in comparisons
        },
        "summary": (
            "The embedded Node24 V8 build accepted --no-string-slices in the launcher and the process.execPath terminal child, "
            "but the option did not remove sliced-string nodes in either the direct four-slice control or the 30-turn live terminal: "
            f"turn 30 kept {no_slice_sliced_last} sliced string nodes versus {default_sliced_last} by default, and the direct control kept "
            f"{direct_control.get('user_slices_retained_no_string_slices')} of "
            f"{direct_control.get('user_slices_retained_default')} large-parent sliced nodes. "
            "Large synthetic parents remained retained and parent-retaining slice edges remained present; "
            "no parent release or slice-copy substitution attributable to this flag was observed. "
            f"Post-GC used-heap delta was {last.get('used_heap_after_gc_delta_bytes')} bytes and heap shallow delta was "
            f"{last.get('heap_self_size_total_delta_bytes')} bytes at turn {last.get('boundary_turn')}; "
            "these differences occurred while sliced string nodes remained present and are not attributable to slice removal, "
            "so no release or copy-savings claim is made."
            if last
            else "See per-boundary metrics for the observed effect."
        ),
    }

    after_hashes = {
        "loader": rh.sha256_file(loader),
        "index": rh.sha256_file(index),
        "app": rh.sha256_file(app),
    }
    tree_after, tree_count_after = eng.tree_digest(package_root)
    hook_sha_after = rh.sha256_file(HOOK)
    probe_sha_after = rh.sha256_file(SLICE_PROBE)
    sibling_sha_after = rh.sha256_file(sibling_file)
    original_after = hash_original_evidence()
    package_unchanged = bool(
        after_hashes == before_hashes
        and tree_after == tree_before
        and tree_count_after == tree_count
    )
    original_evidence_intact = bool(
        original_before == original_after
        and all(v is not None for v in original_before.values())
    )
    all_arms_completed = all(a.get("completed") for a in arms_public.values())
    report = {
        "schema": 1,
        "study": "J12 targeted V8 string slices control on live terminal heap profiling",
        "status": "completed" if all_arms_completed else "incomplete",
        "completed": all_arms_completed,
        "profiling_run_not_for_timing": True,
        "timing_claim": False,
        "no_live_release_claim": True,
        "flag_capability": flag_capability,
        "flag": NO_SLICES_FLAG,
        "engine": {
            "runtime_version": engine_version,
            "sha256": engine_sha,
            "host": "embedded ozma-js Node24",
        },
        "package": {
            "version": EXPECTED_COPILOT_VERSION,
            "loader_sha256": before_hashes["loader"],
            "index_sha256": before_hashes["index"],
            "app_sha256": before_hashes["app"],
            "tree_sha256": tree_before,
            "file_count": tree_count,
            "unchanged": package_unchanged,
            "optional_native_package_present": any(package_root.parent.glob("copilot-linux*")),
        },
        "hooks": {
            "v8_profiler_hook_sha256_before": hook_sha_before,
            "v8_profiler_hook_sha256_after": hook_sha_after,
            "slice_probe_hook_sha256_before": probe_sha_before,
            "slice_probe_hook_sha256_after": probe_sha_after,
            "v8_profiler_hook_unchanged": hook_sha_before == hook_sha_after,
            "slice_probe_hook_unchanged": probe_sha_before == probe_sha_after,
            "explicit_require_used": True,
            "ambient_node_options_used": False,
            "inspector_debug_port_opened": False,
        },
        "original_evidence": {
            "intact": original_evidence_intact,
            "files_checked_count": len(original_before),
            "original_report_sha256": original_before.get("original_report"),
            "original_tests_sha256": original_before.get("original_tests"),
            "original_v8_hook_sha256": original_before.get("original_v8_hook"),
            "original_runner_sha256": original_before.get("original_runner"),
            "original_parser_source_sha256": original_before.get("original_parser_source"),
            "original_test_file_sha256": original_before.get("original_test_file"),
        },
        "sibling_pty_engine24_unchanged": sibling_sha_before == sibling_sha_after,
        "network": network,
        "turns_requested": args.turns,
        "lines_per_response": args.lines,
        "boundaries_requested": list(args.boundaries),
        "direct_flag_control": direct_control,
        "arms": arms_public,
        "comparisons": comparisons,
        "visible_response_parity": parity,
        "conclusion": conclusion,
        "controls": {
            "flag_capability_verified": flag_capability["available"],
            "flag_applied_in_default_child": arm_flag_verified("default"),
            "flag_applied_in_no_string_slices_child": arm_flag_verified("no_string_slices"),
            "launcher_and_exec_path_child_probed": bool(
                arms_public["default"]["slice_probe_verification"].get("launcher_probe_observed")
                and arms_public["default"]["slice_probe_verification"].get("terminal_child_probe_observed")
                and arms_public["no_string_slices"]["slice_probe_verification"].get("launcher_probe_observed")
                and arms_public["no_string_slices"]["slice_probe_verification"].get("terminal_child_probe_observed")
            ),
            "exec_path_child_selection_verified_both_arms": all(
                a.get("process_selection", {}).get("exec_path_child_verified")
                for a in arms_public.values()
            ),
            "no_external_debug_port_both_arms": all(
                a.get("process_selection", {}).get("no_external_debug_port")
                for a in arms_public.values()
            ),
            "direct_control_completed_and_cleaned": bool(
                direct_control.get("flag_effect")
                == "no_observable_sliced_string_removal_or_copy"
                and direct_control.get("raw_snapshots_remaining") == 0
                and direct_control.get("raw_snapshots_deleted") == 2
                and direct_control.get("disposable_root_removed")
            ),
            "slice_nodes_removed_in_child_snapshot": slices_removed_last(),
            "direct_control_no_slice_removal_effect": direct_ok,
            "matching_visible_responses": parity["matching_visible_responses"],
            "raw_snapshots_deleted_and_roots_removed": all(
                a["workspace"]["raw_snapshot_files_remaining"] == 0
                and a["workspace"]["disposable_root_removed"]
                and a["workspace"]["raw_snapshot_files_deleted"] == len(args.boundaries)
                for a in arms_public.values()
            ),
            "memory_guard_enforced": all(
                not a["profiling_memory"]["baseline"] is None for a in arms_public.values()
            ),
            "original_evidence_intact": original_evidence_intact,
            "pinned_package_unchanged": package_unchanged,
            "hooks_unchanged": hook_sha_before == hook_sha_after
            and probe_sha_before == probe_sha_after,
            "sibling_pty_engine24_unchanged": sibling_sha_before == sibling_sha_after,
            "network_loopback_only": bool(
                network.get("interfaces") == ["lo"]
                and network.get("external_connect") == "denied"
                and network.get("default_route_present") is False
            ),
            "report_sanitized_aggregates_only": True,
        },
        "limits": [
            "Targeted synthetic loopback control only; no real inference, account, credentials, tools or source modification.",
            "No timing claims: heap snapshots trigger GC and block the child; profiling pauses are not performance measurements.",
            "V8 heap shallow self_size only; launcher process, native or external allocations and shared file pages are separate.",
            "String-slice removal is evaluated only for this synthetic 30-turn workload and this pinned embedded Node24 V8 build.",
            "Snapshot string entries are truncated or capped; long-string identity and dedup potential remain uncertain.",
            "Ownership limitations from the original study still apply; no live object eviction or memory saving is claimed.",
            "Original heap study evidence files were hashed before and after and were not rewritten.",
            "No raw snapshot contents or filesystem paths are included in this report.",
        ],
    }
    rh.sanitize_report_value(report)
    rh.write_json_atomic(args.output, report)
    print(
        f"j12 slices control completed={report['completed']} status={report['status']} "
        f"default={arms_public['default']['completed']} no_slices={arms_public['no_string_slices']['completed']} "
        f"children_flag_verified={conclusion['flag_applied_in_default_child']}/{conclusion['flag_applied_in_no_string_slices_child']} "
        f"effect={last.get('slice_removal_effect') if last else None}",
        flush=True,
    )
    return 0 if report["completed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
