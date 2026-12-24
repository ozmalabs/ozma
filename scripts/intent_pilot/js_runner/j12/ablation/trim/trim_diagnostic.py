#!/usr/bin/env python3
"""J12 allocator-trim diagnostic on the existing idle fixture.

Separate investigation confined to j12/ablation/trim/. It uses the existing
25-turn fenced_ts + turn-26 idle fixture through pty_engine24.py helpers, the
pinned embedded Node 24 host and real untouched Copilot 1.0.63 npm-loader.js,
inside unshare -Urn with a loopback-only synthetic provider and disposable
HOME/work/control directory.

Three matched arms, all with the same instrumentation (--expose-gc and the
same opt-in trim_probe.cjs preload loading the tiny Rust Node-API addon
ozma_trim.node for glibc malloc_trim(0) / mallinfo2 snapshots):
  no_action     no trigger/action at idle (control wait)
  trim_only     one malloc_trim(0) at idle; no explicit GC
  gc_then_trim  one global.gc() then one malloc_trim(0) at idle

Samples at before_idle, after_2s, after_action, after_1s, after_5s and
after_26 record app/parent PSS anon/file/RSS, heap used/committed, external,
arrayBuffers and allocator mallinfo2 snapshots. Turn 26 proves continuation
and clean /exit. The addon/preload are opt-in diagnostics only and never
loaded or enabled by the normal application; no action runs automatically at
load or exit. No performance claims are made. Only bounded numeric/fixed
evidence and hashes are stored: no raw contents, paths or credentials.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import sys
import time
from pathlib import Path

import pexpect
import psutil

HERE = Path(__file__).resolve().parent
ABLATION = HERE.parent
JS_RUNNER = HERE.parents[2]
for extra in (JS_RUNNER / "session" / "newer", ABLATION):
    if str(extra) not in sys.path:
        sys.path.insert(0, str(extra))

import pty_engine24 as base  # noqa: E402
import run_ablation as prior  # noqa: E402
import idle_diagnostic as idle  # noqa: E402

PROBE = (HERE / "trim_probe.cjs").resolve(strict=True)
ADDON = (HERE / "ozma_trim.node").resolve(strict=True)
NODE_OPTIONS = ["--expose-gc", "--require", str(PROBE)]
NODE_OPTIONS_REPORT = [
    "--expose-gc",
    "--require",
    "j12/ablation/trim/trim_probe.cjs",
]
TURNS = idle.TURNS
LINES = idle.LINES
SETTLE = idle.SETTLE
ARM_LIMIT = 300.0
BEFORE_TRIGGER_S = idle.BEFORE_TRIGGER_S
POST_1S = idle.POST_1S
POST_5S = idle.POST_5S
POLL_MS = 25
ARMS = ("no_action", "trim_only", "gc_then_trim")
FULL_SEQUENCE = [
    ("no_action", 1),
    ("trim_only", 1),
    ("gc_then_trim", 1),
    ("gc_then_trim", 2),
    ("trim_only", 2),
    ("no_action", 2),
]
SMOKE_SEQUENCE = [
    ("no_action", 1),
    ("trim_only", 1),
    ("gc_then_trim", 1),
]
SAMPLE_LABELS = [
    "before_idle",
    "after_2s",
    "after_action",
    "after_1s",
    "after_5s",
    "after_26",
]
MALLINFO_KEYS = (
    "arena",
    "ordblks",
    "smblks",
    "hblks",
    "hblkhd",
    "usmblks",
    "fsmblks",
    "uordblks",
    "fordblks",
    "keepcost",
)
ADDON_INFO_BOOL_KEYS = (
    "glibc_available",
    "malloc_trim_available",
    "mallinfo2_available",
    "automatic_action",
)
ADDON_INFO_INT_KEYS = (
    "mallinfo2_size_bytes",
    "size_t_bytes",
    "napi_module_version",
)
JS_NUMERIC_KEYS = (
    "heap_used_bytes",
    "heap_committed_bytes",
    "external_bytes",
    "array_buffers_bytes",
    "rss_bytes",
    "v8_total_heap_size_bytes",
    "v8_total_physical_size_bytes",
    "v8_heap_size_limit_bytes",
    "v8_used_heap_size_bytes",
    "v8_external_memory_bytes",
    "v8_malloced_memory_bytes",
)


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    import os
    import shutil

    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce loopback-only namespace")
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


def host_glibc_info() -> dict:
    name, version = platform.libc_ver()
    return {
        "libc_name": name or "unknown",
        "libc_version": version or "unknown",
        "glibc_available": name == "glibc" and bool(version),
        "python_platform": sys.platform,
    }


def wait_json_timeout(path: Path, predicate, timeout: float = 10.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = idle.read_json(path)
        if value is not None and predicate(value):
            return value
        time.sleep(0.005)
    return None


def addon_fingerprint() -> dict:
    if not ADDON.is_file():
        raise RuntimeError("missing_trim_addon")
    digest = hashlib.sha256(ADDON.read_bytes()).hexdigest()
    return {
        "basename": ADDON.name,
        "sha256": digest,
        "bytes": ADDON.stat().st_size,
        "source": "j12/ablation/trim/src/lib.rs",
        "crate": "ozma_trim_napi",
        "exports": ["glibcInfo", "mallinfo2", "malloc_trim"],
    }


def sanitize_mallinfo(raw):
    if not isinstance(raw, dict):
        return None
    output = {}
    for key in MALLINFO_KEYS:
        value = raw.get(key)
        if not isinstance(value, int) or isinstance(value, bool) or value < 0:
            return None
        output[key] = value
    return output


def sanitize_addon_info(raw):
    if not isinstance(raw, dict):
        return None
    version = raw.get("glibc_version")
    if not isinstance(version, str) or not version or len(version) > 64:
        return None
    output = {"glibc_version": version}
    for key in ADDON_INFO_BOOL_KEYS:
        value = raw.get(key)
        if not isinstance(value, bool):
            return None
        output[key] = value
    for key in ADDON_INFO_INT_KEYS:
        value = raw.get(key)
        if not isinstance(value, int) or isinstance(value, bool) or value < 0:
            return None
        output[key] = value
    return output


def sanitize_js(raw):
    if not isinstance(raw, dict):
        return None
    output = {}
    for key in ("role", "script_basename", "exec_basename"):
        value = raw.get(key)
        if not isinstance(value, str) or not value or len(value) > 128:
            return None
        output[key] = value
    for key in ("app_isolate", "main_thread", "run_app_env", "expose_gc_available", "addon_loaded", "trigger_applied"):
        value = raw.get(key)
        if not isinstance(value, bool):
            return None
        output[key] = value
    for key in ("addon_error", "trigger_action", "trigger_error", "trigger_gc_method"):
        value = raw.get(key)
        if value is not None and (not isinstance(value, str) or len(value) > 128):
            return None
        output[key] = value
    for key in ("gc_invoked_count", "trim_invoked_count"):
        value = raw.get(key)
        if not isinstance(value, int) or isinstance(value, bool) or value < 0:
            return None
        output[key] = value
    for key in ("trigger_gc_call_ms", "trigger_trim_call_ms"):
        value = raw.get(key)
        if value is not None:
            if not isinstance(value, (int, float)) or isinstance(value, bool) or value < 0:
                return None
            value = round(float(value), 3)
        output[key] = value
    code = raw.get("trigger_trim_return_code")
    if code is not None:
        if not isinstance(code, int) or isinstance(code, bool) or code < 0:
            return None
    output["trigger_trim_return_code"] = code
    addon_info = sanitize_addon_info(raw.get("addon_info"))
    if addon_info is None:
        return None
    output["addon_info"] = addon_info
    mallinfo = sanitize_mallinfo(raw.get("mallinfo2"))
    if mallinfo is None:
        return None
    output["mallinfo2"] = mallinfo
    for key in JS_NUMERIC_KEYS:
        value = raw.get(key)
        if not isinstance(value, (int, float)) or isinstance(value, bool) or value < 0:
            return None
        output[key] = int(value)
    return output


def sanitize_trigger_result(raw):
    if not isinstance(raw, dict):
        return None
    if raw.get("schema") != 1:
        return None
    action = raw.get("action")
    if action not in ("trim", "gc_then_trim"):
        return None
    output = {
        "schema": 1,
        "action": action,
        "pad": raw.get("pad"),
        "applied": raw.get("applied"),
        "role": raw.get("role"),
        "app_isolate": raw.get("app_isolate"),
        "main_thread": raw.get("main_thread"),
        "run_app_env": raw.get("run_app_env"),
        "script_basename": raw.get("script_basename"),
        "exec_basename": raw.get("exec_basename"),
        "addon_loaded": raw.get("addon_loaded"),
        "addon_error": raw.get("addon_error"),
        "gc_invoked_count": raw.get("gc_invoked_count"),
        "trim_invoked_count": raw.get("trim_invoked_count"),
        "trigger_error": raw.get("trigger_error"),
        "trigger_gc_method": raw.get("trigger_gc_method"),
        "trigger_gc_call_ms": raw.get("trigger_gc_call_ms"),
        "trigger_trim_call_ms": raw.get("trigger_trim_call_ms"),
        "trigger_trim_return_code": raw.get("trigger_trim_return_code"),
        "request_counter_at_trigger": raw.get("request_counter_at_trigger"),
    }
    if not isinstance(output["pad"], int) or isinstance(output["pad"], bool) or output["pad"] < 0:
        return None
    for key in ("applied", "app_isolate", "main_thread", "run_app_env", "addon_loaded"):
        if not isinstance(output[key], bool):
            return None
    if output["role"] != "app" or output["script_basename"] != "index.js" or output["exec_basename"] != "ozma-js":
        return None
    if output["trigger_error"] is not None:
        return None
    if output["trigger_gc_method"] not in (None, "global.gc"):
        return None
    for key in ("trigger_gc_call_ms", "trigger_trim_call_ms"):
        value = output.get(key)
        if value is not None:
            if not isinstance(value, (int, float)) or isinstance(value, bool) or value < 0:
                return None
            output[key] = round(float(value), 3)
    code = output.get("trigger_trim_return_code")
    if not isinstance(code, int) or isinstance(code, bool) or code < 0:
        return None
    for key in ("gc_invoked_count", "trim_invoked_count", "request_counter_at_trigger"):
        value = output.get(key)
        if not isinstance(value, int) or isinstance(value, bool) or value < 0:
            return None
    addon_info = sanitize_addon_info(raw.get("addon_info"))
    if addon_info is None:
        return None
    output["addon_info"] = addon_info
    snapshots = {}
    for key in (
        "mallinfo2_before",
        "mallinfo2_after_gc",
        "mallinfo2_after_trim",
        "mallinfo2_after_action",
    ):
        value = raw.get(key)
        if value is None:
            snapshots[key] = None
        else:
            sanitized = sanitize_mallinfo(value)
            if sanitized is None:
                return None
            snapshots[key] = sanitized
    output.update(snapshots)
    if snapshots["mallinfo2_before"] is None or snapshots["mallinfo2_after_trim"] is None or snapshots["mallinfo2_after_action"] is None:
        return None
    if action == "gc_then_trim":
        if snapshots["mallinfo2_after_gc"] is None:
            return None
    elif snapshots["mallinfo2_after_gc"] is not None:
        return None
    return output


def sanitize_identity(raw, role, expected_pid, expected_ppid, host_glibc):
    if not isinstance(raw, dict):
        return None
    stats = sanitize_js(raw)
    if stats is None:
        return None
    pid = raw.get("pid")
    ppid = raw.get("ppid")
    addon_info = stats["addon_info"]
    return {
        "role": stats["role"],
        "app_isolate": stats["app_isolate"],
        "main_thread": stats["main_thread"],
        "run_app_env": stats["run_app_env"],
        "script_basename": stats["script_basename"],
        "exec_basename": stats["exec_basename"],
        "expose_gc_available": stats["expose_gc_available"],
        "addon_loaded": stats["addon_loaded"],
        "addon_error": stats["addon_error"],
        "addon_info": addon_info,
        "gc_invoked_count": stats["gc_invoked_count"],
        "trim_invoked_count": stats["trim_invoked_count"],
        "trigger_applied": stats["trigger_applied"],
        "mallinfo2": stats["mallinfo2"],
        "pid_matches_expected": pid == expected_pid if expected_pid is not None else None,
        "ppid_matches_expected": ppid == expected_ppid if expected_ppid is not None else None,
        "expected_role": role,
        "valid_role": stats["role"] == role,
        "addon_glibc_available": all(
            [
                stats["addon_loaded"] is True,
                addon_info["glibc_available"] is True,
                addon_info["malloc_trim_available"] is True,
                addon_info["mallinfo2_available"] is True,
                addon_info["automatic_action"] is False,
                addon_info["mallinfo2_size_bytes"]
                == 10 * addon_info["size_t_bytes"],
                addon_info["size_t_bytes"] > 0,
            ]
        ),
        "addon_glibc_version_matches_host": bool(
            host_glibc.get("glibc_available")
            and addon_info["glibc_version"] == host_glibc.get("libc_version")
        ),
    }


def all_mallinfo_nonnegative(snapshot) -> bool:
    return sanitize_mallinfo(snapshot) is not None


def run_trial(
    trial_id: str,
    trial_index: int,
    arm: str,
    pass_number: int,
    turns: int,
    lines: int,
    settle: float,
    arm_limit: float,
    before_trigger_s: float,
    post_1s: float,
    post_5s: float,
    results_dir: Path,
    trial_dir: Path,
    engine: Path,
    loader: Path,
    network: dict,
    host_glibc: dict,
) -> dict:
    output_path = trial_dir / f"{trial_id}_{arm}_pass{pass_number}.json"
    partial_path = trial_dir / f"{trial_id}_{arm}_pass{pass_number}.partial.json"
    start = time.monotonic()
    deadline = start + arm_limit
    rows: list[dict] = []
    samples: list[dict] = []
    child = None
    root_ref = None
    server_ctx = None
    server = None
    failure = None
    timed_out = False
    eof_seen = False
    close_method = None
    close_clean = False
    exit_status = None
    signalstatus = None
    trust_prompt_seen = False
    workdir_empty_start = False
    app_pid = None
    parent_pid = None
    identity = {}
    trigger_result = None
    trigger_info = {}
    final_app = None
    final_parent = None
    idle_start = None
    post_anchor = None
    turns_elapsed = None
    after_26_time = None
    turn26_prompt_to_marker_s = None
    total_wall = 0.0
    exit_phase_elapsed = 0.0
    state = {
        "home_files_created": 0,
        "trusted_folder_persisted": False,
        "workdir_unchanged": False,
        "compaction_events": 0,
        "compaction_event_types": [],
        "compaction_event_counts": {},
        "compaction_detected": False,
        "compaction_log_non_threshold_lines": 0,
        "compaction_log_lines_total": 0,
        "compaction_log_warning_lines": 0,
        "session_event_lines_scanned": 0,
    }
    provider_request_total = 0
    provider_response_total = 0
    extra_request_count = 0
    extra_request_turns: list[dict] = []
    marker_checks = 0
    matched_responses = 0
    request_marker_ok = True
    response_marker_ok = True
    response_lengths_ok = True
    visible_marker_ok = True
    disposable_cleaned = False

    try:
        with base.disposable() as (root, home, work):
            root_ref = root
            workdir_empty_start = not any(work.iterdir())
            control_dir = root / "control"
            control_dir.mkdir(mode=0o700)
            try:
                os.chmod(control_dir, 0o700)
            except OSError:
                pass
            server_ctx = base.model_server(lines)
            server = server_ctx.__enter__()
            endpoint = f"http://127.0.0.1:{server.server_port}"
            env = base.child_env(root, home, endpoint)
            env["OZMA_J12_TRIM_PROBE"] = "1"
            env["OZMA_J12_TRIM_DIR"] = str(control_dir)
            argv = [
                *NODE_OPTIONS,
                str(loader),
                "--disable-builtin-mcps",
                "--no-auto-update",
                "--model",
                base.MODEL,
            ]
            try:
                child = pexpect.spawn(
                    str(engine),
                    argv,
                    env=env,
                    cwd=str(work),
                    dimensions=(40, 120),
                    maxread=65536,
                    timeout=30,
                )
                proc = psutil.Process(child.pid)
                idx = child.expect(
                    ["Confirm folder trust", pexpect.EOF, pexpect.TIMEOUT],
                    timeout=min(30, max(1, deadline - time.monotonic())),
                )
                if idx != 0:
                    raise RuntimeError("trust_prompt_missing")
                trust_prompt_seen = True
                child.send("\r")
                child.expect(pexpect.TIMEOUT, timeout=0.5)

                parent_raw = wait_json_timeout(
                    control_dir / "identity_parent.json",
                    lambda item: isinstance(item, dict)
                    and item.get("schema") == 1,
                    timeout=15,
                )
                app_raw = wait_json_timeout(
                    control_dir / "identity_app.json",
                    lambda item: isinstance(item, dict)
                    and item.get("schema") == 1,
                    timeout=15,
                )
                if parent_raw is None or app_raw is None:
                    raise RuntimeError("probe_identity_missing")
                parent_pid = parent_raw.get("pid")
                app_pid = app_raw.get("pid")
                if not isinstance(parent_pid, int) or not isinstance(app_pid, int):
                    raise RuntimeError("probe_identity_bad_pid")
                if parent_pid != child.pid:
                    raise RuntimeError("parent_pid_mismatch")
                if app_raw.get("ppid") != parent_pid or app_pid == parent_pid:
                    raise RuntimeError("app_ppid_mismatch")
                identity = {
                    "app": sanitize_identity(
                        app_raw, "app", app_pid, parent_pid, host_glibc
                    ),
                    "parent": sanitize_identity(
                        parent_raw, "parent", parent_pid, None, host_glibc
                    ),
                }
                if identity["app"] is None or identity["parent"] is None:
                    raise RuntimeError("probe_identity_invalid")
                identity["app_pid_differs_from_parent"] = app_pid != parent_pid
                identity["app_ppid_is_parent"] = app_raw.get("ppid") == parent_pid
                identity["parent_pid_matches_spawned_loader"] = (
                    parent_pid == child.pid
                )
                identity["both_main_thread"] = (
                    app_raw.get("main_thread") is True
                    and parent_raw.get("main_thread") is True
                )
                identity["both_ozma_js_exec"] = (
                    app_raw.get("exec_basename") == "ozma-js"
                    and parent_raw.get("exec_basename") == "ozma-js"
                )
                identity["app_correct_isolate"] = (
                    app_raw.get("app_isolate") is True
                    and app_raw.get("run_app_env") is True
                    and app_raw.get("script_basename") == "index.js"
                )
                identity["parent_isolate"] = (
                    parent_raw.get("app_isolate") is False
                    and parent_raw.get("run_app_env") is False
                )
                identity["addon_loaded_both"] = (
                    identity["app"].get("addon_loaded") is True
                    and identity["parent"].get("addon_loaded") is True
                )
                identity["addon_glibc_available_both"] = (
                    identity["app"].get("addon_glibc_available") is True
                    and identity["parent"].get("addon_glibc_available") is True
                )
                identity["addon_glibc_version_matches_host_both"] = (
                    identity["app"].get("addon_glibc_version_matches_host")
                    is True
                    and identity["parent"].get("addon_glibc_version_matches_host")
                    is True
                )
                identity["expose_gc_available_both"] = (
                    app_raw.get("expose_gc_available") is True
                    and parent_raw.get("expose_gc_available") is True
                )

                request_counter = 0

                def take_sample(label: str, anchor_time: float) -> dict:
                    nonlocal request_counter
                    request_counter += 1
                    request_id = request_counter
                    sample_started = time.monotonic()
                    for role in ("app", "parent"):
                        idle.atomic_json(
                            control_dir / f"request_{role}.json",
                            {"request_id": request_id},
                        )
                    responses = {}
                    for role in ("app", "parent"):
                        raw = wait_json_timeout(
                            control_dir / f"response_{role}.json",
                            lambda item, rid=request_id, r=role: isinstance(
                                item, dict
                            )
                            and item.get("request_id") == rid
                            and item.get("role") == r,
                            timeout=10,
                        )
                        if raw is None:
                            raise RuntimeError(f"sample_response_missing_{role}")
                        sanitized = sanitize_js(raw)
                        if sanitized is None:
                            raise RuntimeError(f"sample_response_invalid_{role}")
                        responses[role] = sanitized
                    sampled_at = time.monotonic()
                    app_proc = idle.smaps_rollup(app_pid)
                    parent_proc = idle.smaps_rollup(parent_pid)
                    if app_proc is None or parent_proc is None:
                        raise RuntimeError("smaps_sample_missing")
                    return {
                        "label": label,
                        "offset_from_idle_start_s": round(
                            sampled_at - idle_start, 3
                        ),
                        "offset_from_post_anchor_s": round(
                            sampled_at - anchor_time, 3
                        ),
                        "sample_request_wall_s": round(
                            sampled_at - sample_started, 3
                        ),
                        "app": {
                            "process": app_proc,
                            "js": responses["app"],
                        },
                        "parent": {
                            "process": parent_proc,
                            "js": responses["parent"],
                        },
                    }

                child.delaybeforesend = 0.02
                for turn in range(turns):
                    now = time.monotonic()
                    if now >= deadline:
                        timed_out = True
                        failure = "arm_deadline_before_turn"
                        break
                    remaining = deadline - now
                    request_marker = f"CTXMARK_{turn:04d}"
                    expected_marker = f"ENDREPLY{turn:04d}"
                    start_requests = len(server.history)
                    child.send(f"{request_marker} generate a sample")
                    child.send("\r")
                    try:
                        child.expect(
                            expected_marker,
                            timeout=min(90.0, max(0.2, remaining)),
                        )
                    except pexpect.TIMEOUT:
                        failure = "marker_timeout"
                        timed_out = time.monotonic() >= deadline - 0.1
                        break
                    except pexpect.EOF:
                        failure = "process_eof_before_marker"
                        break
                    if settle > 0:
                        child.expect(
                            pexpect.TIMEOUT,
                            timeout=min(
                                settle,
                                max(0.01, deadline - time.monotonic()),
                            ),
                        )
                    mem = base.whole_tree_memory(proc)
                    with server.history_lock:
                        recent = list(server.history[start_requests:])
                        provider_request_total = len(server.history)
                        provider_response_total = sum(
                            1
                            for item in server.history
                            if item.get("response_generated")
                        )
                    new_requests = len(recent)
                    candidates = [
                        item
                        for item in recent
                        if item.get("last_turn") == turn
                        and item.get("request_marker") == request_marker
                        and item.get("request_marker_in_body") is True
                        and item.get("response_marker") == expected_marker
                        and item.get("response_generated") is True
                    ]
                    record = candidates[-1] if candidates else {}
                    extra_records = [
                        item for item in recent if item is not record
                    ]
                    extra_this_turn = len(extra_records)
                    extra_request_count += extra_this_turn
                    if extra_this_turn:
                        extra_request_turns.append(
                            {
                                "turn": turn,
                                "extra_count": extra_this_turn,
                                "requests": [
                                    {
                                        "request_marker": item.get(
                                            "request_marker"
                                        ),
                                        "last_turn": item.get("last_turn"),
                                        "request_bytes": item.get(
                                            "request_bytes"
                                        ),
                                        "response_marker": item.get(
                                            "response_marker"
                                        ),
                                        "response_bytes": item.get(
                                            "response_bytes"
                                        ),
                                    }
                                    for item in extra_records
                                ],
                            }
                        )
                    expected_reply = base.synthetic_reply(turn, lines)
                    expected_bytes = len(expected_reply.encode("utf-8"))
                    request_marker_present = bool(candidates)
                    response_matched = bool(candidates)
                    response_bytes = record.get("response_bytes", 0)
                    response_bytes_match = response_bytes == expected_bytes
                    if new_requests < 1 or extra_this_turn:
                        if failure is None:
                            failure = "unexpected_request_count"
                    if not request_marker_present:
                        request_marker_ok = False
                        if failure is None:
                            failure = "prompt_marker_missing"
                    if not response_matched:
                        response_marker_ok = False
                        if failure is None:
                            failure = "response_marker_mismatch"
                    else:
                        matched_responses += 1
                    if not response_bytes_match:
                        response_lengths_ok = False
                        if failure is None:
                            failure = "response_length_mismatch"
                    rows.append(
                        {
                            "turn": turn,
                            "request_marker": request_marker,
                            "request_marker_in_body": request_marker_present,
                            "new_requests": new_requests,
                            "request_bytes": record.get("request_bytes", 0),
                            "response_marker": record.get("response_marker"),
                            "response_bytes": response_bytes,
                            "expected_response_bytes": expected_bytes,
                            "response_bytes_match": response_bytes_match,
                            "response_marker_ok": response_matched,
                            "visible_marker": expected_marker,
                            "visible_ok": True,
                            "tree_pss_kib": mem["pss_kib"],
                            "tree_rss_kib": mem["rss_kib"],
                        }
                    )
                    marker_checks += 1
                    if failure is not None:
                        break
                    if time.monotonic() >= deadline and turn + 1 < turns:
                        timed_out = True
                        failure = "arm_deadline_after_turn"
                        break

                if failure is None and len(rows) == turns:
                    idle_start = time.monotonic()
                    turns_elapsed = round(idle_start - start, 3)
                    samples.append(take_sample("before_idle", idle_start))
                    idle.sleep_until(idle_start + before_trigger_s)
                    samples.append(take_sample("after_2s", idle_start))
                    if arm == "no_action":
                        if (control_dir / "trigger.json").exists():
                            raise RuntimeError("control_trigger_unexpected")
                        if (control_dir / "trigger_result.json").exists():
                            raise RuntimeError("control_trigger_result_unexpected")
                        post_anchor = time.monotonic()
                        trigger_info = {
                            "arm": arm,
                            "trigger_file_written": False,
                            "trigger_file_absent": True,
                            "trigger_result_absent": True,
                            "action": None,
                            "action_applied": False,
                            "gc_applied": False,
                            "trim_applied": False,
                            "gc_invoked_count": 0,
                            "trim_invoked_count": 0,
                            "trigger_write_to_ack_wall_s": None,
                            "gc_call_ms": None,
                            "trim_call_ms": None,
                            "trim_return_code": None,
                            "post_anchor_definition": "after_2s_sample_no_action",
                        }
                    else:
                        app_alive = Path(f"/proc/{app_pid}").exists()
                        parent_alive = Path(f"/proc/{parent_pid}").exists()
                        action = "trim" if arm == "trim_only" else "gc_then_trim"
                        trigger_path = control_dir / "trigger.json"
                        trigger_start = time.monotonic()
                        idle.atomic_json(
                            trigger_path, {"action": action, "pad": 0}
                        )
                        trigger_raw = wait_json_timeout(
                            control_dir / "trigger_result.json",
                            lambda item: isinstance(item, dict)
                            and item.get("schema") == 1
                            and item.get("action") == action,
                            timeout=10,
                        )
                        trigger_ack = time.monotonic()
                        if trigger_raw is None:
                            raise RuntimeError("trigger_result_missing")
                        trigger_result = sanitize_trigger_result(trigger_raw)
                        if trigger_result is None:
                            raise RuntimeError("trigger_result_invalid")
                        post_anchor = trigger_ack
                        private_dir_mode_ok = (
                            control_dir.stat().st_mode & 0o777
                        ) == 0o700
                        trigger_info = {
                            "arm": arm,
                            "trigger_file_written": True,
                            "trigger_file_in_private_disposable_dir": True,
                            "trigger_file_mode_private_dir": private_dir_mode_ok,
                            "trigger_written_after_turn_25": True,
                            "trigger_written_before_turn_26": True,
                            "app_alive_at_trigger": app_alive,
                            "parent_alive_at_trigger": parent_alive,
                            "trigger_write_to_ack_wall_s": round(
                                trigger_ack - trigger_start, 3
                            ),
                            "trigger_result": trigger_result,
                            "action": action,
                            "action_applied": trigger_result.get("applied"),
                            "gc_applied": trigger_result.get(
                                "gc_invoked_count"
                            )
                            == 1,
                            "trim_applied": trigger_result.get(
                                "trim_invoked_count"
                            )
                            == 1,
                            "gc_invoked_count": trigger_result.get(
                                "gc_invoked_count"
                            ),
                            "trim_invoked_count": trigger_result.get(
                                "trim_invoked_count"
                            ),
                            "gc_call_ms": trigger_result.get(
                                "trigger_gc_call_ms"
                            ),
                            "trim_call_ms": trigger_result.get(
                                "trigger_trim_call_ms"
                            ),
                            "trim_return_code": trigger_result.get(
                                "trigger_trim_return_code"
                            ),
                            "post_anchor_definition": "trigger_result_ack",
                        }
                    samples.append(take_sample("after_action", post_anchor))
                    idle.sleep_until(post_anchor + post_1s)
                    samples.append(take_sample("after_1s", post_anchor))
                    idle.sleep_until(post_anchor + post_5s)
                    samples.append(take_sample("after_5s", post_anchor))
                    if arm == "no_action" and (
                        (control_dir / "trigger.json").exists()
                        or (control_dir / "trigger_result.json").exists()
                    ):
                        raise RuntimeError("control_trigger_appeared_late")

                    # Extra turn 26 proves continuation and clean exit.
                    turn = turns
                    request_marker = f"CTXMARK_{turn:04d}"
                    expected_marker = f"ENDREPLY{turn:04d}"
                    start_requests = len(server.history)
                    if time.monotonic() >= deadline:
                        timed_out = True
                        failure = "arm_deadline_before_turn_26"
                    else:
                        prompt_start = time.monotonic()
                        child.send(f"{request_marker} generate a sample")
                        child.send("\r")
                        try:
                            child.expect(
                                expected_marker,
                                timeout=min(
                                    90.0,
                                    max(0.2, deadline - time.monotonic()),
                                ),
                            )
                            turn26_prompt_to_marker_s = round(
                                time.monotonic() - prompt_start, 3
                            )
                        except pexpect.TIMEOUT:
                            failure = "turn_26_marker_timeout"
                            timed_out = time.monotonic() >= deadline - 0.1
                        except pexpect.EOF:
                            failure = "turn_26_eof_before_marker"
                        if failure is None and settle > 0:
                            child.expect(
                                pexpect.TIMEOUT,
                                timeout=min(
                                    settle,
                                    max(0.01, deadline - time.monotonic()),
                                ),
                            )
                        if failure is None:
                            mem = base.whole_tree_memory(proc)
                            with server.history_lock:
                                recent = list(server.history[start_requests:])
                                provider_request_total = len(server.history)
                                provider_response_total = sum(
                                    1
                                    for item in server.history
                                    if item.get("response_generated")
                                )
                            new_requests = len(recent)
                            candidates = [
                                item
                                for item in recent
                                if item.get("last_turn") == turn
                                and item.get("request_marker") == request_marker
                                and item.get("request_marker_in_body") is True
                                and item.get("response_marker") == expected_marker
                                and item.get("response_generated") is True
                            ]
                            record = candidates[-1] if candidates else {}
                            extra_records = [
                                item for item in recent if item is not record
                            ]
                            extra_this_turn = len(extra_records)
                            extra_request_count += extra_this_turn
                            if extra_this_turn:
                                extra_request_turns.append(
                                    {
                                        "turn": turn,
                                        "extra_count": extra_this_turn,
                                        "requests": [
                                            {
                                                "request_marker": item.get(
                                                    "request_marker"
                                                ),
                                                "last_turn": item.get("last_turn"),
                                                "request_bytes": item.get(
                                                    "request_bytes"
                                                ),
                                                "response_marker": item.get(
                                                    "response_marker"
                                                ),
                                                "response_bytes": item.get(
                                                    "response_bytes"
                                                ),
                                            }
                                            for item in extra_records
                                        ],
                                    }
                                )
                            expected_reply = base.synthetic_reply(turn, lines)
                            expected_bytes = len(expected_reply.encode("utf-8"))
                            request_marker_present = bool(candidates)
                            response_matched = bool(candidates)
                            response_bytes = record.get("response_bytes", 0)
                            response_bytes_match = response_bytes == expected_bytes
                            if new_requests < 1 or extra_this_turn:
                                failure = (
                                    failure or "unexpected_request_count_turn_26"
                                )
                            if not request_marker_present:
                                request_marker_ok = False
                                failure = (
                                    failure or "prompt_marker_missing_turn_26"
                                )
                            if not response_matched:
                                response_marker_ok = False
                                failure = (
                                    failure
                                    or "response_marker_mismatch_turn_26"
                                )
                            else:
                                matched_responses += 1
                            if not response_bytes_match:
                                response_lengths_ok = False
                                failure = (
                                    failure or "response_length_mismatch_turn_26"
                                )
                            rows.append(
                                {
                                    "turn": turn,
                                    "request_marker": request_marker,
                                    "request_marker_in_body": request_marker_present,
                                    "new_requests": new_requests,
                                    "request_bytes": record.get(
                                        "request_bytes", 0
                                    ),
                                    "response_marker": record.get(
                                        "response_marker"
                                    ),
                                    "response_bytes": response_bytes,
                                    "expected_response_bytes": expected_bytes,
                                    "response_bytes_match": response_bytes_match,
                                    "response_marker_ok": response_matched,
                                    "visible_marker": expected_marker,
                                    "visible_ok": True,
                                    "tree_pss_kib": mem["pss_kib"],
                                    "tree_rss_kib": mem["rss_kib"],
                                }
                            )
                            marker_checks += 1
                            after_26_time = time.monotonic()
                            samples.append(
                                take_sample("after_26", post_anchor)
                            )

                completed_turns = len(rows)
                if failure is None and completed_turns == turns + 1:
                    close_method = "/exit"
                    child.send("/exit")
                    child.send("\r")
                    try:
                        eof = child.expect(
                            [pexpect.EOF, pexpect.TIMEOUT], timeout=20
                        )
                        eof_seen = eof == 0
                    except pexpect.TIMEOUT:
                        eof_seen = False
                    if eof_seen:
                        child.close()
                    else:
                        child.close(force=True)
                    exit_status = child.exitstatus
                    signalstatus = child.signalstatus
                    close_clean = (
                        eof_seen
                        and exit_status == 0
                        and signalstatus is None
                        and close_method == "/exit"
                    )
                    if not close_clean and failure is None:
                        failure = "unclean_exit"
                else:
                    idle.cleanup_child(child)
                    close_method = "ctrl_c_twice_or_forced"
                    exit_status = child.exitstatus
                    signalstatus = child.signalstatus
                    close_clean = False
                if after_26_time is not None:
                    exit_phase_elapsed = round(
                        time.monotonic() - after_26_time, 3
                    )
                total_wall = round(time.monotonic() - start, 3)
                final_app_raw = idle.read_json(control_dir / "final_app.json")
                final_parent_raw = idle.read_json(
                    control_dir / "final_parent.json"
                )
                final_app = sanitize_js(final_app_raw)
                final_parent = sanitize_js(final_parent_raw)
                state = base.home_state(home, work)
            finally:
                idle.cleanup_child(child)
                if server_ctx is not None:
                    try:
                        server_ctx.__exit__(None, None, None)
                    except Exception:
                        pass
                    server_ctx = None
        disposable_cleaned = not root_ref.exists()
    except Exception as exc:
        failure = failure or f"exception_{type(exc).__name__}"
        total_wall = round(time.monotonic() - start, 3)
        if root_ref is not None:
            disposable_cleaned = not root_ref.exists()
        if child is not None:
            idle.cleanup_child(child)
        if server_ctx is not None:
            try:
                server_ctx.__exit__(None, None, None)
            except Exception:
                pass

    samples_by_label = {sample["label"]: sample for sample in samples}
    expected_total_turns = turns + 1
    identity_checks = bool(identity) and all(
        [
            identity.get("app_correct_isolate"),
            identity.get("parent_isolate"),
            identity.get("both_main_thread"),
            identity.get("both_ozma_js_exec"),
            identity.get("app_pid_differs_from_parent"),
            identity.get("app_ppid_is_parent"),
            identity.get("parent_pid_matches_spawned_loader"),
            identity.get("expose_gc_available_both"),
            identity.get("addon_loaded_both"),
            identity.get("addon_glibc_available_both"),
            identity.get("addon_glibc_version_matches_host_both"),
        ]
    )
    sample_labels_ok = [sample["label"] for sample in samples] == SAMPLE_LABELS
    sample_roles_ok = bool(samples) and all(
        sample["app"]["js"].get("role") == "app"
        and sample["app"]["js"].get("app_isolate") is True
        and sample["app"]["js"].get("run_app_env") is True
        and sample["parent"]["js"].get("role") == "parent"
        and sample["parent"]["js"].get("app_isolate") is False
        and sample["app"]["js"].get("addon_loaded") is True
        and sample["parent"]["js"].get("addon_loaded") is True
        for sample in samples
    )
    sample_mallinfo_nonnegative = bool(samples) and all(
        all_mallinfo_nonnegative(sample[side]["js"].get("mallinfo2"))
        for sample in samples
        for side in ("app", "parent")
    )
    sample_addon_available = bool(samples) and all(
        sample[side]["js"]["addon_info"]["glibc_available"] is True
        and sample[side]["js"]["addon_info"]["malloc_trim_available"] is True
        and sample[side]["js"]["addon_info"]["mallinfo2_available"] is True
        and sample[side]["js"]["addon_info"]["automatic_action"] is False
        and sample[side]["js"]["addon_info"]["glibc_version"]
        == host_glibc.get("libc_version")
        for sample in samples
        for side in ("app", "parent")
    )
    sample_fields_ok = bool(samples) and all(
        all(
            sample["app"]["process"].get(key) is not None
            and sample["parent"]["process"].get(key) is not None
            for key in ("pss_anon_kib", "pss_file_kib", "pss_kib", "rss_kib")
        )
        and all(
            isinstance(sample[side]["js"].get(key), int)
            and sample[side]["js"].get(key) >= 0
            for side in ("app", "parent")
            for key in JS_NUMERIC_KEYS
        )
        for sample in samples
    )
    schedule_checks = {}
    if sample_labels_ok:
        tolerance_2 = max(0.02, min(0.20, before_trigger_s * 0.2))
        tolerance_post = lambda interval: max(0.02, min(0.20, interval * 0.2))
        schedule_checks = {
            "before_idle_offset_small": (
                abs(samples_by_label["before_idle"]["offset_from_idle_start_s"])
                <= 0.5
            ),
            "after_2s_waited": (
                samples_by_label["after_2s"]["offset_from_idle_start_s"]
                >= before_trigger_s - tolerance_2
            ),
            "after_action_after_after_2s": (
                samples_by_label["after_action"]["offset_from_idle_start_s"]
                >= samples_by_label["after_2s"]["offset_from_idle_start_s"]
            ),
            "after_1s_waited": (
                samples_by_label["after_1s"]["offset_from_post_anchor_s"]
                >= post_1s - tolerance_post(post_1s)
            ),
            "after_5s_waited": (
                samples_by_label["after_5s"]["offset_from_post_anchor_s"]
                >= post_5s - tolerance_post(post_5s)
            ),
            "after_26_after_5s": (
                samples_by_label["after_26"]["offset_from_idle_start_s"]
                > samples_by_label["after_5s"]["offset_from_idle_start_s"]
            ),
        }
    schedule_ok = bool(schedule_checks) and all(schedule_checks.values())
    app_gc_counts = {
        label: samples_by_label[label]["app"]["js"]["gc_invoked_count"]
        for label in SAMPLE_LABELS
        if label in samples_by_label
    }
    app_trim_counts = {
        label: samples_by_label[label]["app"]["js"]["trim_invoked_count"]
        for label in SAMPLE_LABELS
        if label in samples_by_label
    }
    parent_gc_counts = {
        label: samples_by_label[label]["parent"]["js"]["gc_invoked_count"]
        for label in SAMPLE_LABELS
        if label in samples_by_label
    }
    parent_trim_counts = {
        label: samples_by_label[label]["parent"]["js"]["trim_invoked_count"]
        for label in SAMPLE_LABELS
        if label in samples_by_label
    }
    final_app_gc = final_app.get("gc_invoked_count") if final_app else None
    final_app_trim = (
        final_app.get("trim_invoked_count") if final_app else None
    )
    final_parent_gc = (
        final_parent.get("gc_invoked_count") if final_parent else None
    )
    final_parent_trim = (
        final_parent.get("trim_invoked_count") if final_parent else None
    )
    final_mallinfo_ok = (
        all_mallinfo_nonnegative(final_app.get("mallinfo2"))
        if final_app
        else False
    ) and (
        all_mallinfo_nonnegative(final_parent.get("mallinfo2"))
        if final_parent
        else False
    )
    final_addon_ok = bool(
        final_app
        and final_parent
        and final_app.get("addon_loaded") is True
        and final_parent.get("addon_loaded") is True
        and final_app["addon_info"]["glibc_available"] is True
        and final_parent["addon_info"]["glibc_available"] is True
    )
    if arm == "no_action":
        action_checks = {
            "trigger_file_not_written": trigger_info.get(
                "trigger_file_written"
            )
            is False
            and trigger_info.get("trigger_file_absent") is True,
            "trigger_result_absent": trigger_info.get("trigger_result_absent")
            is True,
            "no_action_applied": trigger_info.get("action_applied") is False,
            "app_never_gcs": all(value == 0 for value in app_gc_counts.values()),
            "app_never_trims": all(
                value == 0 for value in app_trim_counts.values()
            ),
            "parent_never_gcs": all(
                value == 0 for value in parent_gc_counts.values()
            ),
            "parent_never_trims": all(
                value == 0 for value in parent_trim_counts.values()
            ),
            "final_app_counts_zero": final_app_gc == 0
            and final_app_trim == 0,
            "final_parent_counts_zero": final_parent_gc == 0
            and final_parent_trim == 0,
            "no_exit_action_increment": final_app_gc
            == app_gc_counts.get("after_26")
            and final_app_trim == app_trim_counts.get("after_26"),
        }
    elif arm == "trim_only":
        action_checks = {
            "trigger_file_written": trigger_info.get(
                "trigger_file_written"
            )
            is True
            and trigger_info.get("trigger_file_mode_private_dir") is True,
            "trigger_written_after_turn_25": trigger_info.get(
                "trigger_written_after_turn_25"
            )
            is True,
            "trigger_written_before_turn_26": trigger_info.get(
                "trigger_written_before_turn_26"
            )
            is True,
            "app_alive_at_trigger": trigger_info.get("app_alive_at_trigger")
            is True,
            "parent_alive_at_trigger": trigger_info.get(
                "parent_alive_at_trigger"
            )
            is True,
            "trigger_result_valid": trigger_result is not None,
            "action_applied_trim_in_app_isolate": bool(trigger_result)
            and trigger_result.get("applied") is True
            and trigger_result.get("action") == "trim"
            and trigger_result.get("role") == "app"
            and trigger_result.get("app_isolate") is True
            and trigger_result.get("run_app_env") is True
            and trigger_result.get("script_basename") == "index.js"
            and trigger_result.get("exec_basename") == "ozma-js",
            "gc_not_invoked": bool(trigger_result)
            and trigger_result.get("gc_invoked_count") == 0
            and trigger_result.get("trigger_gc_method") is None
            and trigger_result.get("mallinfo2_after_gc") is None,
            "trim_invoked_once": bool(trigger_result)
            and trigger_result.get("trim_invoked_count") == 1,
            "trim_return_nonnegative": bool(trigger_result)
            and isinstance(trigger_result.get("trigger_trim_return_code"), int)
            and trigger_result.get("trigger_trim_return_code") >= 0,
            "trim_call_ms_recorded": bool(trigger_result)
            and isinstance(trigger_result.get("trigger_trim_call_ms"), (int, float))
            and trigger_result.get("trigger_trim_call_ms") >= 0,
            "app_before_action_zero_counts": all(
                app_gc_counts.get(label) == 0
                and app_trim_counts.get(label) == 0
                for label in ("before_idle", "after_2s")
            ),
            "app_after_action_trim_once_no_gc": all(
                app_gc_counts.get(label) == 0
                and app_trim_counts.get(label) == 1
                for label in (
                    "after_action",
                    "after_1s",
                    "after_5s",
                    "after_26",
                )
            ),
            "parent_never_gcs_or_trims": all(
                value == 0 for value in parent_gc_counts.values()
            )
            and all(value == 0 for value in parent_trim_counts.values()),
            "final_app_counts": final_app_gc == 0 and final_app_trim == 1,
            "final_parent_counts": final_parent_gc == 0
            and final_parent_trim == 0,
            "no_exit_action_increment": final_app_gc
            == app_gc_counts.get("after_26")
            and final_app_trim == app_trim_counts.get("after_26"),
        }
    else:
        action_checks = {
            "trigger_file_written": trigger_info.get(
                "trigger_file_written"
            )
            is True
            and trigger_info.get("trigger_file_mode_private_dir") is True,
            "trigger_written_after_turn_25": trigger_info.get(
                "trigger_written_after_turn_25"
            )
            is True,
            "trigger_written_before_turn_26": trigger_info.get(
                "trigger_written_before_turn_26"
            )
            is True,
            "app_alive_at_trigger": trigger_info.get("app_alive_at_trigger")
            is True,
            "parent_alive_at_trigger": trigger_info.get(
                "parent_alive_at_trigger"
            )
            is True,
            "trigger_result_valid": trigger_result is not None,
            "action_applied_gc_then_trim_in_app_isolate": bool(trigger_result)
            and trigger_result.get("applied") is True
            and trigger_result.get("action") == "gc_then_trim"
            and trigger_result.get("role") == "app"
            and trigger_result.get("app_isolate") is True
            and trigger_result.get("run_app_env") is True
            and trigger_result.get("script_basename") == "index.js"
            and trigger_result.get("exec_basename") == "ozma-js",
            "gc_invoked_once": bool(trigger_result)
            and trigger_result.get("gc_invoked_count") == 1
            and trigger_result.get("trigger_gc_method") == "global.gc"
            and isinstance(trigger_result.get("trigger_gc_call_ms"), (int, float))
            and trigger_result.get("trigger_gc_call_ms") >= 0
            and trigger_result.get("mallinfo2_after_gc") is not None,
            "trim_invoked_once": bool(trigger_result)
            and trigger_result.get("trim_invoked_count") == 1,
            "trim_return_nonnegative": bool(trigger_result)
            and isinstance(trigger_result.get("trigger_trim_return_code"), int)
            and trigger_result.get("trigger_trim_return_code") >= 0,
            "trim_call_ms_recorded": bool(trigger_result)
            and isinstance(trigger_result.get("trigger_trim_call_ms"), (int, float))
            and trigger_result.get("trigger_trim_call_ms") >= 0,
            "app_before_action_zero_counts": all(
                app_gc_counts.get(label) == 0
                and app_trim_counts.get(label) == 0
                for label in ("before_idle", "after_2s")
            ),
            "app_after_action_gc_trim_once": all(
                app_gc_counts.get(label) == 1
                and app_trim_counts.get(label) == 1
                for label in (
                    "after_action",
                    "after_1s",
                    "after_5s",
                    "after_26",
                )
            ),
            "parent_never_gcs_or_trims": all(
                value == 0 for value in parent_gc_counts.values()
            )
            and all(value == 0 for value in parent_trim_counts.values()),
            "final_app_counts": final_app_gc == 1 and final_app_trim == 1,
            "final_parent_counts": final_parent_gc == 0
            and final_parent_trim == 0,
            "no_exit_action_increment": final_app_gc
            == app_gc_counts.get("after_26")
            and final_app_trim == app_trim_counts.get("after_26"),
        }
    trigger_snapshots_ok = bool(final_mallinfo_ok and final_addon_ok)
    if trigger_result is not None:
        trigger_snapshots_ok = trigger_snapshots_ok and all(
            snapshot is None or all_mallinfo_nonnegative(snapshot)
            for snapshot in (
                trigger_result.get("mallinfo2_before"),
                trigger_result.get("mallinfo2_after_gc"),
                trigger_result.get("mallinfo2_after_trim"),
                trigger_result.get("mallinfo2_after_action"),
            )
        )
    workload_completed = bool(
        failure is None
        and not timed_out
        and len(rows) == expected_total_turns
        and marker_checks == expected_total_turns
        and matched_responses == expected_total_turns
        and request_marker_ok
        and response_marker_ok
        and response_lengths_ok
        and visible_marker_ok
        and provider_request_total == expected_total_turns
        and provider_response_total == expected_total_turns
        and extra_request_count == 0
        and close_clean
        and close_method == "/exit"
        and exit_status == 0
        and signalstatus is None
        and identity_checks
        and sample_labels_ok
        and sample_roles_ok
        and sample_mallinfo_nonnegative
        and sample_addon_available
        and sample_fields_ok
        and schedule_ok
        and trigger_snapshots_ok
        and all(action_checks.values())
    )
    completed = workload_completed
    if failure is None and not completed:
        failure = "completion_check_failed"
    trial_checks = {
        "all_26_markers_verified": marker_checks == expected_total_turns
        and len(rows) == expected_total_turns
        and all(row["visible_ok"] for row in rows),
        "all_provider_requests_matched": provider_request_total
        == expected_total_turns
        and extra_request_count == 0,
        "all_server_responses_matched": provider_response_total
        == expected_total_turns
        and matched_responses == expected_total_turns,
        "all_response_lengths_ok": response_lengths_ok,
        "request_markers_in_bodies": request_marker_ok,
        "response_markers_in_responses": response_marker_ok,
        "identity_checks": identity_checks,
        "addon_glibc_available_and_matched": identity.get(
            "addon_glibc_available_both", False
        )
        and identity.get("addon_glibc_version_matches_host_both", False)
        and sample_addon_available
        and final_addon_ok,
        "mallinfo2_snapshots_valid_nonnegative": sample_mallinfo_nonnegative
        and trigger_snapshots_ok
        and final_mallinfo_ok,
        "sample_labels_complete": sample_labels_ok,
        "sample_roles_and_isolates_ok": sample_roles_ok,
        "sample_fields_ok": sample_fields_ok,
        "schedule_ok": schedule_ok,
        "schedule_checks": schedule_checks,
        **action_checks,
        "close_clean_exit": close_clean
        and close_method == "/exit"
        and exit_status == 0
        and signalstatus is None,
        "workspace_clean": state["workdir_unchanged"] is True
        and state["trusted_folder_persisted"] is False
        and disposable_cleaned is True,
        "network_isolated": network.get("interfaces") == ["lo"]
        and network.get("default_route_present") is False
        and network.get("external_connect") == "denied",
    }
    report = {
        "trial_id": trial_id,
        "trial_index": trial_index,
        "arm": arm,
        "pass": pass_number,
        "response_variant": "fenced_ts",
        "turns_requested": turns,
        "extra_turn_requested": True,
        "total_turns_requested": expected_total_turns,
        "lines_per_response": lines,
        "settle_s": settle,
        "arm_limit_seconds": arm_limit,
        "schedule_s": {
            "before_trigger": before_trigger_s,
            "post_action_1": post_1s,
            "post_action_5": post_5s,
        },
        "node_options": NODE_OPTIONS_REPORT,
        "probe": {
            "preload": "j12/ablation/trim/trim_probe.cjs",
            "addon": "j12/ablation/trim/ozma_trim.node",
            "opt_in_env": "OZMA_J12_TRIM_PROBE=1",
            "private_dir_mode": "0700",
            "poll_interval_ms": POLL_MS,
            "exit_action": False,
            "normal_app_not_enabled": True,
        },
        "completed": completed,
        "workload_completed": workload_completed,
        "timed_out": timed_out,
        "failure": failure,
        "turns_completed": len(rows),
        "observed_output_markers": sum(
            1 for row in rows if row.get("visible_ok")
        ),
        "missing_markers": [
            f"ENDREPLY{turn:04d}"
            for turn in range(expected_total_turns)
            if not any(
                row["turn"] == turn and row["visible_ok"] for row in rows
            )
        ],
        "provider_request_count": provider_request_total,
        "server_response_count": provider_response_total,
        "extra_provider_request_count": extra_request_count,
        "extra_provider_request_turns": extra_request_turns,
        "request_markers_in_provider_bodies": request_marker_ok,
        "response_markers_in_server_responses": response_marker_ok,
        "response_lengths_ok": response_lengths_ok,
        "matched_completion_responses": matched_responses,
        "timings": {
            "turns_1_to_25_elapsed_s": turns_elapsed,
            "trigger_wall_s": trigger_info.get("trigger_write_to_ack_wall_s"),
            "gc_call_ms": trigger_info.get("gc_call_ms"),
            "trim_call_ms": trigger_info.get("trim_call_ms"),
            "turn_26_prompt_to_marker_s": turn26_prompt_to_marker_s,
            "exit_phase_elapsed_s": exit_phase_elapsed,
            "total_wall_s": total_wall,
        },
        "identity": identity,
        "trigger": trigger_info,
        "samples": samples,
        "app_gc_invoked_counts_by_label": app_gc_counts,
        "app_trim_invoked_counts_by_label": app_trim_counts,
        "parent_gc_invoked_counts_by_label": parent_gc_counts,
        "parent_trim_invoked_counts_by_label": parent_trim_counts,
        "final_status": {
            "app": final_app,
            "parent": final_parent,
        },
        "checks": trial_checks,
        "rows": rows,
        "close": {
            "method": close_method,
            "clean": close_clean,
            "eof_seen": eof_seen,
            "exit_status": exit_status,
            "signal": signalstatus,
        },
        "workspace": {
            "empty_at_start": workdir_empty_start,
            "session_only_folder_confirmation": trust_prompt_seen,
            "workdir_unchanged": state["workdir_unchanged"],
            "trusted_folder_persisted": state["trusted_folder_persisted"],
            "home_files_created": state["home_files_created"],
            "disposable_cleaned": disposable_cleaned,
            "private_control_dir_cleaned": disposable_cleaned,
            "compaction_events": state["compaction_events"],
            "compaction_detected": state["compaction_detected"],
        },
        "credentials": {
            "github_token_env": False,
            "provider_api_key_env": False,
            "provider_bearer_token_env": False,
        },
        "tool_grants": [],
        "network": network,
        "partial_preserved": not completed,
    }
    base.write_json(output_path, report)
    if completed:
        if partial_path.exists():
            partial_path.unlink(missing_ok=True)
    else:
        partial = dict(report)
        partial["status"] = "timed_out" if timed_out else "incomplete"
        partial["preserved_partial"] = True
        partial["rows_preserved"] = len(rows)
        partial["samples_preserved"] = len(samples)
        base.write_json(partial_path, partial)
    return report


def trial_summary(report: dict) -> dict:
    return {key: value for key, value in report.items() if key not in ("rows",)}


def sample_value(
    report: dict,
    label: str,
    side: str,
    namespace: str,
    key: str,
    subkey: str | None = None,
):
    for sample in report.get("samples", []):
        if sample.get("label") == label:
            value = sample.get(side, {}).get(namespace, {})
            if not isinstance(value, dict):
                return None
            value = value.get(key)
            if subkey is not None:
                if not isinstance(value, dict):
                    return None
                value = value.get(subkey)
            return value
    return None


def derived_metrics(report: dict) -> dict:
    def diff(label_a, label_b, side, namespace, key, subkey=None):
        a = sample_value(report, label_a, side, namespace, key, subkey)
        b = sample_value(report, label_b, side, namespace, key, subkey)
        if a is None or b is None:
            return None
        return b - a

    metrics = {}
    for label in SAMPLE_LABELS:
        for side in ("app", "parent"):
            for key in ("pss_anon_kib", "pss_file_kib", "pss_kib", "rss_kib"):
                metrics[f"{side}_{key}_at_{label}"] = sample_value(
                    report, label, side, "process", key
                )
            for key in (
                "heap_used_bytes",
                "heap_committed_bytes",
                "external_bytes",
                "array_buffers_bytes",
            ):
                metrics[f"{side}_{key}_at_{label}"] = sample_value(
                    report, label, side, "js", key
                )
            for key in MALLINFO_KEYS:
                metrics[f"{side}_mallinfo2_{key}_at_{label}"] = sample_value(
                    report, label, side, "js", "mallinfo2", key
                )
    for label in ("after_action", "after_1s", "after_5s", "after_26"):
        for side in ("app", "parent"):
            metrics[f"{side}_pss_anon_delta_after_2s_to_{label}_kib"] = diff(
                "after_2s", label, side, "process", "pss_anon_kib"
            )
            metrics[f"{side}_pss_file_delta_after_2s_to_{label}_kib"] = diff(
                "after_2s", label, side, "process", "pss_file_kib"
            )
            for key in (
                "heap_used_bytes",
                "heap_committed_bytes",
                "external_bytes",
                "array_buffers_bytes",
            ):
                metrics[f"{side}_{key}_delta_after_2s_to_{label}"] = diff(
                    "after_2s", label, side, "js", key
                )
            for key in MALLINFO_KEYS:
                metrics[f"{side}_mallinfo2_{key}_delta_after_2s_to_{label}"] = diff(
                    "after_2s", label, side, "js", "mallinfo2", key
                )
    metrics["trigger"] = {
        key: report.get("trigger", {}).get(key)
        for key in (
            "action",
            "trigger_file_written",
            "action_applied",
            "gc_invoked_count",
            "trim_invoked_count",
            "gc_call_ms",
            "trim_call_ms",
            "trim_return_code",
            "trigger_write_to_ack_wall_s",
        )
    }
    metrics["timings"] = report.get("timings")
    return metrics


def build_summary(
    mode: str,
    turns: int,
    lines: int,
    schedule: dict,
    sequence: list,
    trial_reports: list[dict],
    network: dict,
    package_before: dict,
    package_after: dict,
    engine: dict,
    host_glibc: dict,
    addon_info: dict,
) -> dict:
    by_arm_pass = {
        (report["arm"], report["pass"]): report for report in trial_reports
    }
    all_checks = {
        "all_trials_present": len(trial_reports) == len(sequence),
        "all_trials_completed": bool(trial_reports)
        and all(report.get("completed") for report in trial_reports),
        "all_trials_correct": bool(trial_reports)
        and all(
            all(
                value is True
                for key, value in report.get("checks", {}).items()
                if key != "schedule_checks"
            )
            and all(report.get("checks", {}).get("schedule_checks", {}).values())
            for report in trial_reports
        ),
        "all_26_markers_verified": bool(trial_reports)
        and all(
            report.get("observed_output_markers") == turns + 1
            and not report.get("missing_markers")
            for report in trial_reports
        ),
        "all_response_lengths_verified": bool(trial_reports)
        and all(report.get("response_lengths_ok") for report in trial_reports),
        "all_clean_exit": bool(trial_reports)
        and all(
            report.get("close", {}).get("clean") is True
            and report.get("close", {}).get("method") == "/exit"
            and report.get("close", {}).get("exit_status") == 0
            and report.get("close", {}).get("signal") is None
            for report in trial_reports
        ),
        "all_addon_glibc_available_and_matched": bool(trial_reports)
        and all(
            report.get("checks", {}).get("addon_glibc_available_and_matched")
            is True
            for report in trial_reports
        ),
        "all_mallinfo2_snapshots_valid_nonnegative": bool(trial_reports)
        and all(
            report.get("checks", {}).get(
                "mallinfo2_snapshots_valid_nonnegative"
            )
            is True
            for report in trial_reports
        ),
        "all_action_arms_match": bool(trial_reports)
        and all(
            all(
                report.get("checks", {}).get(key) is True
                for key in (
                    (
                        "trigger_file_not_written",
                        "trigger_result_absent",
                        "no_action_applied",
                        "app_never_gcs",
                        "app_never_trims",
                        "parent_never_gcs",
                        "parent_never_trims",
                        "no_exit_action_increment",
                    )
                    if report.get("arm") == "no_action"
                    else (
                        "trigger_file_written",
                        "action_applied_trim_in_app_isolate",
                        "gc_not_invoked",
                        "trim_invoked_once",
                        "trim_return_nonnegative",
                        "trim_call_ms_recorded",
                        "app_after_action_trim_once_no_gc",
                        "parent_never_gcs_or_trims",
                        "no_exit_action_increment",
                    )
                    if report.get("arm") == "trim_only"
                    else (
                        "trigger_file_written",
                        "action_applied_gc_then_trim_in_app_isolate",
                        "gc_invoked_once",
                        "trim_invoked_once",
                        "trim_return_nonnegative",
                        "trim_call_ms_recorded",
                        "app_after_action_gc_trim_once",
                        "parent_never_gcs_or_trims",
                        "no_exit_action_increment",
                    )[:]
                )
            )
            for report in trial_reports
        ),
        "all_samples_complete_and_isolated": bool(trial_reports)
        and all(
            report.get("checks", {}).get("sample_labels_complete") is True
            and report.get("checks", {}).get("sample_roles_and_isolates_ok")
            is True
            and report.get("checks", {}).get("sample_fields_ok") is True
            for report in trial_reports
        ),
        "all_schedules_ok": bool(trial_reports)
        and all(
            report.get("checks", {}).get("schedule_ok") is True
            for report in trial_reports
        ),
        "all_workspace_clean": bool(trial_reports)
        and all(
            report.get("workspace", {}).get("workdir_unchanged") is True
            and report.get("workspace", {}).get("trusted_folder_persisted")
            is False
            and report.get("workspace", {}).get("disposable_cleaned") is True
            for report in trial_reports
        ),
        "all_network_isolated": bool(trial_reports)
        and all(
            report.get("network", {}).get("interfaces") == ["lo"]
            and report.get("network", {}).get("default_route_present") is False
            and report.get("network", {}).get("external_connect") == "denied"
            for report in trial_reports
        ),
        "package_and_engine_unchanged": package_before == package_after,
    }
    passes = sorted({report["pass"] for report in trial_reports})
    comparisons = {}
    for pass_number in passes:
        arms_for_pass = {
            arm: by_arm_pass.get((arm, pass_number))
            for arm in ARMS
            if by_arm_pass.get((arm, pass_number))
        }
        entry = {"pass": pass_number, "available": len(arms_for_pass) == len(ARMS)}
        if entry["available"]:
            metrics = {
                arm: derived_metrics(report)
                for arm, report in arms_for_pass.items()
            }
            keys = [
                "app_pss_anon_kib_at_before_idle",
                "app_pss_anon_kib_at_after_2s",
                "app_pss_anon_kib_at_after_action",
                "app_pss_anon_kib_at_after_1s",
                "app_pss_anon_kib_at_after_5s",
                "app_pss_anon_kib_at_after_26",
                "parent_pss_anon_kib_at_after_action",
                "app_heap_used_bytes_delta_after_2s_to_after_action",
                "app_heap_used_bytes_delta_after_2s_to_after_1s",
                "app_heap_used_bytes_delta_after_2s_to_after_5s",
                "app_heap_committed_bytes_delta_after_2s_to_after_action",
                "app_external_bytes_delta_after_2s_to_after_action",
                "app_pss_anon_delta_after_2s_to_after_action_kib",
                "app_pss_anon_delta_after_2s_to_after_1s_kib",
                "app_pss_anon_delta_after_2s_to_after_5s_kib",
                "app_mallinfo2_arena_delta_after_2s_to_after_action",
                "app_mallinfo2_arena_delta_after_2s_to_after_1s",
                "app_mallinfo2_arena_delta_after_2s_to_after_5s",
                "app_mallinfo2_uordblks_delta_after_2s_to_after_action",
                "app_mallinfo2_fordblks_delta_after_2s_to_after_action",
                "app_mallinfo2_hblkhd_delta_after_2s_to_after_action",
                "app_mallinfo2_keepcost_delta_after_2s_to_after_action",
                "trigger",
                "timings",
            ]
            entry["arms"] = {
                arm: {key: metrics[arm].get(key) for key in keys}
                for arm in ARMS
            }
            entry["trim_return_codes"] = {
                "trim_only": metrics["trim_only"].get("trigger", {}).get(
                    "trim_return_code"
                ),
                "gc_then_trim": metrics["gc_then_trim"]
                .get("trigger", {})
                .get("trim_return_code"),
            }
        comparisons[f"pass_{pass_number}"] = entry

    # Descriptive arithmetic across repeated passes (if present), no significance
    # or production performance claim is made.
    arm_aggregates = {}
    for arm in ARMS:
        reports = [r for r in trial_reports if r.get("arm") == arm]
        if not reports:
            continue
        def avg(fn):
            values = [fn(r) for r in reports if fn(r) is not None]
            return sum(values) / len(values) if values else None
        aggregated = {
            "trials": [r["trial_id"] for r in reports],
        }
        for label in SAMPLE_LABELS:
            for field, side, namespace, key in (
                ("app_pss_anon_kib", "app", "process", "pss_anon_kib"),
                ("parent_pss_anon_kib", "parent", "process", "pss_anon_kib"),
                ("app_heap_used_bytes", "app", "js", "heap_used_bytes"),
                ("app_heap_committed_bytes", "app", "js", "heap_committed_bytes"),
                ("app_external_bytes", "app", "js", "external_bytes"),
                ("app_array_buffers_bytes", "app", "js", "array_buffers_bytes"),
                ("app_mallinfo2_arena", "app", "js", "mallinfo2"),
                ("app_mallinfo2_uordblks", "app", "js", "mallinfo2"),
                ("app_mallinfo2_fordblks", "app", "js", "mallinfo2"),
            ):
                if key == "mallinfo2":
                    subkey = field.split("_")[-1]
                    fn = lambda r, l=label, s=side, f=field, sk=subkey: (
                        sample_value(r, l, s, "js", "mallinfo2")
                        or {}
                    ).get(sk)
                else:
                    fn = lambda r, l=label, s=side, n=namespace, k=key: sample_value(
                        r, l, s, n, k
                    )
                aggregated[f"{field}_mean_at_{label}"] = avg(fn)
        arm_aggregates[arm] = aggregated

    trim_pss_trials = {}
    for report in trial_reports:
        if report.get("arm") not in ("trim_only", "gc_then_trim"):
            continue
        metrics = derived_metrics(report)
        trim_pss_trials[report["trial_id"]] = {
            "arm": report["arm"],
            "pass": report["pass"],
            "app_pss_anon_delta_after_2s_to_after_action_kib": metrics.get(
                "app_pss_anon_delta_after_2s_to_after_action_kib"
            ),
            "app_pss_anon_delta_after_2s_to_after_1s_kib": metrics.get(
                "app_pss_anon_delta_after_2s_to_after_1s_kib"
            ),
            "app_pss_anon_delta_after_2s_to_after_5s_kib": metrics.get(
                "app_pss_anon_delta_after_2s_to_after_5s_kib"
            ),
            "trim_return_code": report.get("trigger", {}).get(
                "trim_return_code"
            ),
        }
    trim_drops = [
        item["app_pss_anon_delta_after_2s_to_after_1s_kib"]
        for item in trim_pss_trials.values()
        if isinstance(
            item["app_pss_anon_delta_after_2s_to_after_1s_kib"], (int, float)
        )
    ]
    threshold_kib = 8192
    ineffective = bool(trim_drops) and all(
        drop > -threshold_kib for drop in trim_drops
    )
    if not trim_drops:
        stop_decision = "inconclusive_no_complete_trim_trials"
        stop_triggered = True
    elif ineffective:
        stop_decision = "stop_allocator_trim_investigation_ineffective"
        stop_triggered = True
    else:
        stop_decision = "not_stopped_trim_released_anonymous_pss_in_diagnostic"
        stop_triggered = False

    summary = {
        "task": "J12 allocator-trim diagnostic: glibc malloc_trim/mallinfo2 on idle fixture",
        "mode": mode,
        "scope": (
            "Investigation confined to j12/ablation/trim; additive files only; "
            "old ablation/trim-unrelated results untouched; no sibling edits"
        ),
        "question": (
            "Does the process allocator hold free pages after the idle 25-turn "
            "fixture, and does one malloc_trim(0) (alone or after one full GC) "
            "reduce app/parent PSS anon versus no action, before/after 1s and "
            "5s, while turn 26 continues and /exit is clean?"
        ),
        "host": "embedded ozma-js Node24",
        "host_glibc": host_glibc,
        "addon": addon_info,
        "engine": engine,
        "package_before": package_before,
        "package_after": package_after,
        "package_unchanged": package_before == package_after,
        "network": network,
        "design": {
            "arms": list(ARMS),
            "sequence": [
                {"trial_index": index, "arm": arm, "pass": pass_number}
                for index, (arm, pass_number) in enumerate(sequence)
            ],
            "turns_before_idle": turns,
            "extra_turn": turns + 1,
            "lines_per_response": lines,
            "response_variant": "fenced_ts (pty_engine24 synthetic_reply)",
            "sample_labels": list(SAMPLE_LABELS),
            "schedule_s": schedule,
            "node_options": NODE_OPTIONS_REPORT,
            "actions": {
                "no_action": "no trigger and no action; control wait",
                "trim_only": "one addon malloc_trim(0) at idle; no explicit GC",
                "gc_then_trim": "one global.gc() then one malloc_trim(0) at idle",
            },
            "instrumentation": (
                "same opt-in preload/addon loaded in both app and parent; "
                "private-file request/trigger polling at 25 ms; actions only "
                "in app isolate; no automatic load/exit action"
            ),
            "normal_app_not_enabled": True,
            "model": base.MODEL,
            "provider": "documented BYOK anthropic loopback",
            "max_prompt_tokens_env": base.MAX_PROMPT_TOKENS,
            "max_output_tokens_env": base.MAX_OUTPUT_TOKENS,
            "package": "original untouched @github/copilot@1.0.63 npm-loader.js",
        },
        "checks": all_checks,
        "all_checks_ok": all(all_checks.values()),
        "comparisons": comparisons,
        "arm_aggregates_descriptive": arm_aggregates,
        "trial_summaries": [trial_summary(report) for report in trial_reports],
        "derived_metrics_by_trial": {
            report["trial_id"]: derived_metrics(report)
            for report in trial_reports
        },
        "trim_pss_anon_evidence_by_trial": trim_pss_trials,
        "stop_if_ineffective_rule": {
            "threshold_kib": threshold_kib,
            "rule": (
                "If every trim_only/gc_then_trim trial fails to lower app PSS "
                "anon by at least 8 MiB after_2s->after_1s, stop and document "
                "allocator trim ineffective; otherwise record release evidence "
                "but keep opt-in only and make no performance claim."
            ),
            "stop_if_ineffective_triggered": stop_triggered,
            "stop_decision": stop_decision,
        },
        "claim_of_benefit": False,
        "performance_claims": False,
        "interpretation": (
            "Allocator evidence is descriptive only. Compare app/parent PSS "
            "anon, heap, external and mallinfo2 snapshots across no_action, "
            "trim_only and gc_then_trim; no performance claim or automatic "
            "production behavior is made. If trim does not measurably reduce "
            "app PSS anon, document stopping rather than enabling it."
        ),
        "limitations": [
            "Additive investigation confined to j12/ablation/trim; old ablation evidence and sibling files were not modified.",
            "Real untouched Copilot 1.0.63 npm-loader.js on embedded Node 24.22.1, loopback-only synthetic provider, unshare -Urn, disposable HOME/work/control, no credentials or tools.",
            "Small matched diagnostic with one trial per arm/pass (6 full trials in two reversed passes) on a shared host; no statistical significance or production performance claim.",
            "Rust Node-API addon exposes explicit glibc mallinfo2/malloc_trim and glibc info only; it is loaded only by the opt-in preload with OZMA_J12_TRIM_PROBE=1 and never loaded or enabled by the normal application; no automatic action at load or exit.",
            "Both app and parent load the same instrumentation and answer sample requests; only the app isolate applies the one-off trigger action. Parent is a passive control for allocator action.",
            "malloc_trim(0) may release only glibc malloc arena free pages; V8/Node/native/mmapped allocations outside glibc arena may stay mapped, and PSS anon is sampled, not a leak proof.",
            "The 25 ms private-file polling in both processes is identical across arms but adds small event-loop/filesystem activity; trigger latency includes that polling interval.",
            "Control no_action has no trigger event: its after_action anchor is the after_2s sample point; actual offsets are stored.",
            "No raw reply/request text, file paths or credentials are stored; private control/sample/trigger files live only in the disposable root and are removed with it.",
        ],
    }
    return summary


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--turns", type=int, default=None)
    parser.add_argument("--lines", type=int, default=LINES)
    parser.add_argument("--settle", type=float, default=SETTLE)
    parser.add_argument("--arm-limit", type=float, default=ARM_LIMIT)
    parser.add_argument("--before-trigger", type=float, default=BEFORE_TRIGGER_S)
    parser.add_argument("--post-1s", type=float, default=POST_1S)
    parser.add_argument("--post-5s", type=float, default=POST_5S)
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)

    network = base.enforce_network_policy()
    package_before = prior.package_fingerprint()
    engine = base.DEFAULT_ENGINE24.resolve(strict=True)
    loader = base.DEFAULT_PACKAGE / "npm-loader.js"
    engine_info = prior.engine_fingerprint()
    host_glibc = host_glibc_info()
    addon_info = addon_fingerprint()
    if not PROBE.is_file():
        raise SystemExit("missing owned trim probe")
    if not ADDON.is_file():
        raise SystemExit("missing owned trim addon")
    if not host_glibc["glibc_available"]:
        raise SystemExit("glibc not available")

    mode = "smoke" if args.smoke else "full"
    turns = args.turns if args.turns is not None else (1 if args.smoke else TURNS)
    if turns < 1 or args.lines < 1:
        parser.error("turns and lines must be positive")
    if args.before_trigger < 0 or args.post_1s < 0 or args.post_5s < 0:
        parser.error("idle schedule durations must be non-negative")
    sequence = SMOKE_SEQUENCE if args.smoke else FULL_SEQUENCE
    results_dir = args.results_dir
    trial_dir = results_dir / (
        "trim_smoke_trials" if args.smoke else "trim_trials"
    )
    results_dir.mkdir(parents=True, exist_ok=True)
    trial_dir.mkdir(parents=True, exist_ok=True)
    schedule = {
        "before_trigger": args.before_trigger,
        "post_action_1": args.post_1s,
        "post_action_5": args.post_5s,
    }
    trial_reports = []
    for index, (arm, pass_number) in enumerate(sequence, start=1):
        trial_id = f"r{index:02d}"
        print(
            f"start {trial_id} arm={arm} pass={pass_number} turns={turns} "
            f"lines={args.lines} extra_turn={turns + 1}",
            flush=True,
        )
        report = run_trial(
            trial_id,
            index,
            arm,
            pass_number,
            turns,
            args.lines,
            args.settle,
            args.arm_limit,
            args.before_trigger,
            args.post_1s,
            args.post_5s,
            results_dir,
            trial_dir,
            engine,
            loader,
            network,
            host_glibc,
        )
        trial_reports.append(report)
        metrics = derived_metrics(report)
        print(
            f"done {trial_id} arm={arm} pass={pass_number} "
            f"completed={report['completed']} failure={report['failure']} "
            f"turns={report['turns_completed']}/{turns + 1} "
            f"app_anon_before={metrics.get('app_pss_anon_kib_at_before_idle')} "
            f"app_anon_2s={metrics.get('app_pss_anon_kib_at_after_2s')} "
            f"app_anon_action={metrics.get('app_pss_anon_kib_at_after_action')} "
            f"app_anon_1s={metrics.get('app_pss_anon_kib_at_after_1s')} "
            f"app_anon_5s={metrics.get('app_pss_anon_kib_at_after_5s')} "
            f"app_anon_26={metrics.get('app_pss_anon_kib_at_after_26')} "
            f"trim_code={report.get('trigger', {}).get('trim_return_code')} "
            f"gc={report.get('trigger', {}).get('gc_invoked_count')} "
            f"trim={report.get('trigger', {}).get('trim_invoked_count')} "
            f"trigger_wall_s={report.get('timings', {}).get('trigger_wall_s')}",
            flush=True,
        )
    package_after = prior.package_fingerprint()
    summary = build_summary(
        mode,
        turns,
        args.lines,
        schedule,
        sequence,
        trial_reports,
        network,
        package_before,
        package_after,
        engine_info,
        host_glibc,
        addon_info,
    )
    forbidden = prior.check_no_forbidden_patterns(summary)
    summary["forbidden_pattern_scan"] = {
        "clean": not forbidden,
        "patterns_checked": len(prior.FORBIDDEN_RESULT_PATTERNS),
        "hit_count": len(forbidden),
    }
    if forbidden:
        summary["all_checks_ok"] = False
    summary_name = "trim_smoke_summary.json" if args.smoke else "trim_summary.json"
    output = results_dir / summary_name
    base.write_json(output, summary)
    print(
        f"summary={summary_name} checks_ok={summary['all_checks_ok']} "
        f"trials={len(trial_reports)} forbidden_clean={not forbidden}",
        flush=True,
    )
    return 0 if summary["all_checks_ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
