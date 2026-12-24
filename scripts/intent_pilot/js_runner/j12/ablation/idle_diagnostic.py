#!/usr/bin/env python3
"""J12 supplementary pre-exit matched 25-turn fenced_ts idle-GC diagnostic.

Separate from the earlier exit-GC ablation evidence (whose files are not
modified). Two matched arms run the same untouched Copilot 1.0.63 npm-loader
through embedded Node 24.22.1 with --expose-gc and an owned opt-in preload
(idle_probe.cjs), loopback-only synthetic provider, disposable HOME/work and
unshare -Urn:

  gc_intervention  writes one trigger file after turn 25 while interactive and
                   idle; the app-isolate preload performs one global.gc().
  control_wait     no trigger file and no GC; waits identically.

Both arms then receive turn 26 to prove continuation and exit via /exit.
Identical samples at before_idle, after_2s, after_trigger, after_1s, after_5s,
after_10s and after_26 record app vs parent PSS anon/file/RSS and app/parent
heap used/committed/external/arrayBuffers, plus wall and trigger/GC durations.
Only bounded numeric/fixed evidence is stored; no raw contents, paths or
credentials.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import time
from pathlib import Path

import pexpect
import psutil

HERE = Path(__file__).resolve().parent
JS_RUNNER = HERE.parents[1]
SESSION_NEWER = JS_RUNNER / "session" / "newer"
if str(SESSION_NEWER) not in sys.path:
    sys.path.insert(0, str(SESSION_NEWER))
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import pty_engine24 as base  # noqa: E402
import run_ablation as prior  # noqa: E402

PROBE = (HERE / "idle_probe.cjs").resolve(strict=True)
NODE_OPTIONS = ["--expose-gc", "--require", str(PROBE)]
NODE_OPTIONS_REPORT = [
    "--expose-gc",
    "--require",
    "j12/ablation/idle_probe.cjs",
]
TURNS = 25
EXTRA_TURN = 26
LINES = 1000
SETTLE = 0.02
ARM_LIMIT = 300.0
BEFORE_TRIGGER_S = 2.0
POST_1S = 1.0
POST_5S = 5.0
POST_10S = 10.0
POLL_MS = 25
FULL_SEQUENCE = [
    ("gc_intervention", 1),
    ("control_wait", 1),
    ("control_wait", 2),
    ("gc_intervention", 2),
]
SMOKE_SEQUENCE = [
    ("gc_intervention", 1),
    ("control_wait", 1),
]
ARMS = ("gc_intervention", "control_wait")
SAMPLE_LABELS = [
    "before_idle",
    "after_2s",
    "after_trigger",
    "after_1s",
    "after_5s",
    "after_10s",
    "after_26",
]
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
JS_FIXED_KEYS = (
    "role",
    "app_isolate",
    "main_thread",
    "run_app_env",
    "script_basename",
    "exec_basename",
    "expose_gc_available",
    "gc_invoked_count",
    "trigger_applied",
    "trigger_error",
    "trigger_gc_method",
    "trigger_gc_call_ms",
    "trigger_seen_after_requests",
)


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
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


def read_json(path: Path):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def atomic_json(path: Path, value: dict) -> None:
    base.write_json(path, value)


def wait_json(path: Path, deadline: float, predicate):
    while time.monotonic() < deadline:
        value = read_json(path)
        if value is not None and predicate(value):
            return value
        time.sleep(0.005)
    return None


def sanitize_js(raw: dict | None) -> dict | None:
    if not isinstance(raw, dict):
        return None
    output = {}
    for key in JS_FIXED_KEYS:
        value = raw.get(key)
        if key in ("gc_invoked_count", "trigger_seen_after_requests") and value is not None:
            if not isinstance(value, int) or isinstance(value, bool) or value < 0:
                return None
            output[key] = value
        elif key == "trigger_gc_call_ms" and value is not None:
            if not isinstance(value, (int, float)) or isinstance(value, bool) or value < 0:
                return None
            output[key] = round(float(value), 3)
        elif key in (
            "app_isolate",
            "main_thread",
            "run_app_env",
            "expose_gc_available",
            "trigger_applied",
        ):
            if value is not None and not isinstance(value, bool):
                return None
            output[key] = value
        else:
            output[key] = value
    for key in JS_NUMERIC_KEYS:
        value = raw.get(key)
        if not isinstance(value, (int, float)) or isinstance(value, bool) or value < 0:
            return None
        output[key] = int(value)
    return output


def sanitize_identity(raw: dict | None, role: str, expected_pid: int | None, expected_ppid: int | None) -> dict | None:
    if not isinstance(raw, dict):
        return None
    stats = sanitize_js(raw)
    if stats is None:
        return None
    pid = raw.get("pid")
    ppid = raw.get("ppid")
    return {
        "role": stats.get("role"),
        "app_isolate": stats.get("app_isolate"),
        "main_thread": stats.get("main_thread"),
        "run_app_env": stats.get("run_app_env"),
        "script_basename": stats.get("script_basename"),
        "exec_basename": stats.get("exec_basename"),
        "expose_gc_available": stats.get("expose_gc_available"),
        "gc_invoked_count": stats.get("gc_invoked_count"),
        "trigger_applied": stats.get("trigger_applied"),
        "pid_matches_expected": pid == expected_pid if expected_pid is not None else None,
        "ppid_matches_expected": ppid == expected_ppid if expected_ppid is not None else None,
        "expected_role": role,
        "valid_role": stats.get("role") == role,
    }


def sanitize_trigger_result(raw: dict | None) -> dict | None:
    if not isinstance(raw, dict):
        return None
    if raw.get("schema") != 1 or raw.get("action") != "gc":
        return None
    output = {}
    for key in (
        "schema",
        "role",
        "app_isolate",
        "main_thread",
        "run_app_env",
        "script_basename",
        "exec_basename",
        "action",
        "applied",
        "gc_method",
        "gc_error",
        "gc_invoked_count",
        "gc_call_ms",
        "request_counter_at_trigger",
    ):
        output[key] = raw.get(key)
    if not isinstance(output.get("gc_invoked_count"), int):
        return None
    if not isinstance(output.get("gc_call_ms"), (int, float)):
        return None
    output["gc_call_ms"] = round(float(output["gc_call_ms"]), 3)
    return output


def smaps_rollup(pid: int) -> dict | None:
    try:
        text = Path(f"/proc/{pid}/smaps_rollup").read_text(encoding="utf-8")
    except OSError:
        return None
    values = {}
    for line in text.splitlines()[1:]:
        if ":" not in line:
            continue
        key, rest = line.split(":", 1)
        parts = rest.split()
        if parts and parts[0].isdigit():
            values[key] = int(parts[0])
    return {
        "pss_kib": values.get("Pss", 0),
        "pss_anon_kib": values.get("Pss_Anon", 0),
        "pss_file_kib": values.get("Pss_File", 0),
        "rss_kib": values.get("Rss", 0),
    }


def cleanup_child(child) -> None:
    if child is None:
        return
    try:
        if child.isalive():
            try:
                child.send("\x03")
                time.sleep(0.1)
                child.send("\x03")
                child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=3)
                if child.isalive():
                    child.close(force=True)
            except Exception:
                child.close(force=True)
        else:
            child.close()
    except Exception:
        try:
            child.close(force=True)
        except Exception:
            pass


def sleep_until(target: float) -> None:
    delay = target - time.monotonic()
    if delay > 0:
        time.sleep(delay)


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
    post_10s: float,
    results_dir: Path,
    trial_dir: Path,
    engine: Path,
    loader: Path,
    network: dict,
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
    identity_raw = {}
    identity = {}
    trigger_result_raw = None
    trigger_result = None
    trigger_info = {}
    final_app_raw = None
    final_parent_raw = None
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
            env["OZMA_J12_IDLE_PROBE"] = "1"
            env["OZMA_J12_IDLE_DIR"] = str(control_dir)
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

                parent_raw = wait_json(
                    control_dir / "identity_parent.json",
                    time.monotonic() + 15,
                    lambda item: isinstance(item, dict) and item.get("schema") == 1,
                )
                app_raw = wait_json(
                    control_dir / "identity_app.json",
                    time.monotonic() + 15,
                    lambda item: isinstance(item, dict) and item.get("schema") == 1,
                )
                if parent_raw is None or app_raw is None:
                    raise RuntimeError("probe_identity_missing")
                identity_raw = {"app": app_raw, "parent": parent_raw}
                parent_pid = parent_raw.get("pid")
                app_pid = app_raw.get("pid")
                if not isinstance(parent_pid, int) or not isinstance(app_pid, int):
                    raise RuntimeError("probe_identity_bad_pid")
                if parent_pid != child.pid:
                    raise RuntimeError("parent_pid_mismatch")
                if app_raw.get("ppid") != parent_pid or app_pid == parent_pid:
                    raise RuntimeError("app_ppid_mismatch")
                identity = {
                    "app": sanitize_identity(app_raw, "app", app_pid, parent_pid),
                    "parent": sanitize_identity(
                        parent_raw, "parent", parent_pid, None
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
                    and identity["app"].get("expose_gc_available") is True
                )
                identity["parent_isolate"] = (
                    parent_raw.get("app_isolate") is False
                    and parent_raw.get("run_app_env") is False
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
                        atomic_json(
                            control_dir / f"request_{role}.json",
                            {"request_id": request_id},
                        )
                    responses = {}
                    for role in ("app", "parent"):
                        raw = wait_json(
                            control_dir / f"response_{role}.json",
                            time.monotonic() + 10,
                            lambda item, rid=request_id, r=role: isinstance(
                                item, dict
                            )
                            and item.get("request_id") == rid
                            and item.get("role") == r,
                        )
                        if raw is None:
                            raise RuntimeError(f"sample_response_missing_{role}")
                        sanitized = sanitize_js(raw)
                        if sanitized is None:
                            raise RuntimeError(f"sample_response_invalid_{role}")
                        responses[role] = sanitized
                    sampled_at = time.monotonic()
                    app_proc = smaps_rollup(app_pid)
                    parent_proc = smaps_rollup(parent_pid)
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
                    extra_records = [item for item in recent if item is not record]
                    extra_this_turn = len(extra_records)
                    extra_request_count += extra_this_turn
                    if extra_this_turn:
                        extra_request_turns.append(
                            {
                                "turn": turn,
                                "extra_count": extra_this_turn,
                                "requests": [
                                    {
                                        "request_marker": item.get("request_marker"),
                                        "last_turn": item.get("last_turn"),
                                        "request_bytes": item.get("request_bytes"),
                                        "response_marker": item.get("response_marker"),
                                        "response_bytes": item.get("response_bytes"),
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
                    sleep_until(idle_start + before_trigger_s)
                    samples.append(take_sample("after_2s", idle_start))
                    if arm == "gc_intervention":
                        app_alive = Path(f"/proc/{app_pid}").exists()
                        parent_alive = Path(f"/proc/{parent_pid}").exists()
                        trigger_path = control_dir / "trigger.json"
                        trigger_start = time.monotonic()
                        atomic_json(trigger_path, {"action": "gc"})
                        trigger_raw = wait_json(
                            control_dir / "trigger_result.json",
                            time.monotonic() + 10,
                            lambda item: isinstance(item, dict)
                            and item.get("schema") == 1
                            and item.get("action") == "gc",
                        )
                        trigger_ack = time.monotonic()
                        if trigger_raw is None:
                            raise RuntimeError("trigger_result_missing")
                        trigger_result_raw = trigger_raw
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
                            "gc_applied": trigger_result.get("applied"),
                            "gc_call_ms": trigger_result.get("gc_call_ms"),
                            "gc_invoked_count": trigger_result.get(
                                "gc_invoked_count"
                            ),
                            "post_anchor_definition": "trigger_result_ack",
                        }
                    else:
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
                            "gc_applied": False,
                            "gc_invoked_count": 0,
                            "trigger_write_to_ack_wall_s": None,
                            "gc_call_ms": None,
                            "post_anchor_definition": "after_2s_sample_no_trigger",
                        }
                    samples.append(take_sample("after_trigger", post_anchor))
                    sleep_until(post_anchor + post_1s)
                    samples.append(take_sample("after_1s", post_anchor))
                    sleep_until(post_anchor + post_5s)
                    samples.append(take_sample("after_5s", post_anchor))
                    sleep_until(post_anchor + post_10s)
                    samples.append(take_sample("after_10s", post_anchor))
                    if arm == "control_wait" and (
                        (control_dir / "trigger.json").exists()
                        or (control_dir / "trigger_result.json").exists()
                    ):
                        raise RuntimeError("control_trigger_appeared_late")

                    # Extra turn 26 proves the app is still interactive and the
                    # same session continues after the idle GC/wait window.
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
                                failure = failure or "unexpected_request_count_turn_26"
                            if not request_marker_present:
                                request_marker_ok = False
                                failure = failure or "prompt_marker_missing_turn_26"
                            if not response_matched:
                                response_marker_ok = False
                                failure = (
                                    failure or "response_marker_mismatch_turn_26"
                                )
                            else:
                                matched_responses += 1
                            if not response_bytes_match:
                                response_lengths_ok = False
                                failure = failure or "response_length_mismatch_turn_26"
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
                    cleanup_child(child)
                    close_method = "ctrl_c_twice_or_forced"
                    exit_status = child.exitstatus
                    signalstatus = child.signalstatus
                    close_clean = False
                if after_26_time is not None:
                    exit_phase_elapsed = round(time.monotonic() - after_26_time, 3)
                total_wall = round(time.monotonic() - start, 3)
                final_app_raw = read_json(control_dir / "final_app.json")
                final_parent_raw = read_json(control_dir / "final_parent.json")
                final_app = sanitize_js(final_app_raw)
                final_parent = sanitize_js(final_parent_raw)
                state = base.home_state(home, work)
                if control_dir.exists():
                    # Control directory and all private trigger/sample files
                    # live inside the disposable root and are removed with it.
                    pass
            finally:
                cleanup_child(child)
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
            cleanup_child(child)
        if server_ctx is not None:
            try:
                server_ctx.__exit__(None, None, None)
            except Exception:
                pass

    samples_by_label = {sample["label"]: sample for sample in samples}
    expected_total_turns = turns + 1
    # Per-trial correctness and intervention checks.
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
        ]
    )
    sample_labels_ok = [sample["label"] for sample in samples] == SAMPLE_LABELS
    sample_roles_ok = bool(samples) and all(
        isinstance(sample.get("app"), dict)
        and isinstance(sample.get("parent"), dict)
        and sample["app"]["js"].get("role") == "app"
        and sample["app"]["js"].get("app_isolate") is True
        and sample["app"]["js"].get("run_app_env") is True
        and sample["parent"]["js"].get("role") == "parent"
        and sample["parent"]["js"].get("app_isolate") is False
        for sample in samples
    )
    sample_fields_ok = bool(samples) and all(
        all(
            sample["app"]["process"].get(key) is not None
            for key in ("pss_anon_kib", "pss_file_kib", "pss_kib", "rss_kib")
        )
        and all(
            sample["parent"]["process"].get(key) is not None
            for key in ("pss_anon_kib", "pss_file_kib", "pss_kib", "rss_kib")
        )
        and all(
            isinstance(sample[role]["js"].get(key), int)
            for role in ("app", "parent")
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
            "after_trigger_after_after_2s": (
                samples_by_label["after_trigger"]["offset_from_idle_start_s"]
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
            "after_10s_waited": (
                samples_by_label["after_10s"]["offset_from_post_anchor_s"]
                >= post_10s - tolerance_post(post_10s)
            ),
            "after_26_after_10s": (
                samples_by_label["after_26"]["offset_from_idle_start_s"]
                > samples_by_label["after_10s"]["offset_from_idle_start_s"]
            ),
        }
    schedule_ok = bool(schedule_checks) and all(schedule_checks.values())
    app_counts = {
        label: samples_by_label[label]["app"]["js"]["gc_invoked_count"]
        for label in SAMPLE_LABELS
        if label in samples_by_label
    }
    parent_counts = {
        label: samples_by_label[label]["parent"]["js"]["gc_invoked_count"]
        for label in SAMPLE_LABELS
        if label in samples_by_label
    }
    app_triggers = {
        label: samples_by_label[label]["app"]["js"]["trigger_applied"]
        for label in SAMPLE_LABELS
        if label in samples_by_label
    }
    final_app_count = final_app.get("gc_invoked_count") if final_app else None
    final_parent_count = (
        final_parent.get("gc_invoked_count") if final_parent else None
    )
    final_app_trigger = (
        final_app.get("trigger_applied") if final_app else None
    )
    if arm == "gc_intervention":
        intervention_checks = {
            "trigger_file_written": trigger_info.get("trigger_file_written")
            is True,
            "trigger_written_after_turn_25": trigger_info.get(
                "trigger_written_after_turn_25"
            )
            is True,
            "trigger_written_before_turn_26": trigger_info.get(
                "trigger_written_before_turn_26"
            )
            is True,
            "app_alive_at_trigger": trigger_info.get("app_alive_at_trigger") is True,
            "parent_alive_at_trigger": trigger_info.get("parent_alive_at_trigger")
            is True,
            "trigger_result_valid": trigger_result is not None,
            "trigger_applied_in_app_isolate": bool(trigger_result)
            and trigger_result.get("applied") is True
            and trigger_result.get("role") == "app"
            and trigger_result.get("app_isolate") is True
            and trigger_result.get("run_app_env") is True
            and trigger_result.get("script_basename") == "index.js"
            and trigger_result.get("exec_basename") == "ozma-js",
            "gc_method_global_gc": bool(trigger_result)
            and trigger_result.get("gc_method") == "global.gc",
            "gc_error_null": bool(trigger_result)
            and trigger_result.get("gc_error") is None,
            "gc_invoked_once": bool(trigger_result)
            and trigger_result.get("gc_invoked_count") == 1,
            "trigger_wall_recorded": isinstance(
                trigger_info.get("trigger_write_to_ack_wall_s"), (int, float)
            )
            and trigger_info.get("trigger_write_to_ack_wall_s") >= 0,
            "app_before_trigger_zero_gc": all(
                app_counts.get(label) == 0
                for label in ("before_idle", "after_2s")
            ),
            "app_after_trigger_one_gc": all(
                app_counts.get(label) == 1
                for label in (
                    "after_trigger",
                    "after_1s",
                    "after_5s",
                    "after_10s",
                    "after_26",
                )
            ),
            "app_trigger_flag_after": all(
                app_triggers.get(label) is True
                for label in (
                    "after_trigger",
                    "after_1s",
                    "after_5s",
                    "after_10s",
                    "after_26",
                )
            ),
            "parent_never_gcs": all(value == 0 for value in parent_counts.values())
            and final_parent_count == 0,
            "final_app_gc_count_matches": final_app_count == 1,
            "final_app_trigger_flag": final_app_trigger is True,
            "no_exit_gc_increment": final_app_count
            == app_counts.get("after_26"),
        }
    else:
        intervention_checks = {
            "trigger_file_not_written": trigger_info.get("trigger_file_written")
            is False
            and trigger_info.get("trigger_file_absent") is True,
            "trigger_result_absent": trigger_info.get("trigger_result_absent")
            is True,
            "no_gc_applied": trigger_info.get("gc_applied") is False,
            "app_never_gcs": all(value == 0 for value in app_counts.values()),
            "app_trigger_never_set": all(
                value is False for value in app_triggers.values()
            ),
            "parent_never_gcs": all(value == 0 for value in parent_counts.values()),
            "final_app_gc_count_zero": final_app_count == 0,
            "final_app_trigger_false": final_app_trigger is False,
            "final_parent_gc_count_zero": final_parent_count == 0,
            "no_exit_gc_increment": final_app_count
            == app_counts.get("after_26"),
        }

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
        and sample_fields_ok
        and schedule_ok
        and all(intervention_checks.values())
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
        "sample_labels_complete": sample_labels_ok,
        "sample_roles_and_isolates_ok": sample_roles_ok,
        "sample_fields_ok": sample_fields_ok,
        "schedule_ok": schedule_ok,
        "schedule_checks": schedule_checks,
        **intervention_checks,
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
            "post_trigger_1": post_1s,
            "post_trigger_5": post_5s,
            "post_trigger_10": post_10s,
        },
        "node_options": NODE_OPTIONS_REPORT,
        "probe": {
            "preload": "j12/ablation/idle_probe.cjs",
            "opt_in_env": "OZMA_J12_IDLE_PROBE=1",
            "private_dir_mode": "0700",
            "poll_interval_ms": POLL_MS,
            "exit_gc": False,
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
            "turn_26_prompt_to_marker_s": turn26_prompt_to_marker_s,
            "exit_phase_elapsed_s": exit_phase_elapsed,
            "total_wall_s": total_wall,
        },
        "identity": identity,
        "trigger": trigger_info,
        "samples": samples,
        "app_gc_invoked_counts_by_label": app_counts,
        "parent_gc_invoked_counts_by_label": parent_counts,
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


def sample_value(report: dict, label: str, side: str, namespace: str, key: str):
    for sample in report.get("samples", []):
        if sample.get("label") == label:
            return sample.get(side, {}).get(namespace, {}).get(key)
    return None


def derived_metrics(report: dict) -> dict:
    def diff(label_a, label_b, side, namespace, key):
        a = sample_value(report, label_a, side, namespace, key)
        b = sample_value(report, label_b, side, namespace, key)
        if a is None or b is None:
            return None
        return b - a

    metrics = {}
    for label in SAMPLE_LABELS:
        metrics[f"app_pss_anon_kib_at_{label}"] = sample_value(
            report, label, "app", "process", "pss_anon_kib"
        )
        metrics[f"parent_pss_anon_kib_at_{label}"] = sample_value(
            report, label, "parent", "process", "pss_anon_kib"
        )
        metrics[f"app_pss_file_kib_at_{label}"] = sample_value(
            report, label, "app", "process", "pss_file_kib"
        )
        metrics[f"parent_pss_file_kib_at_{label}"] = sample_value(
            report, label, "parent", "process", "pss_file_kib"
        )
        metrics[f"app_rss_kib_at_{label}"] = sample_value(
            report, label, "app", "process", "rss_kib"
        )
        metrics[f"parent_rss_kib_at_{label}"] = sample_value(
            report, label, "parent", "process", "rss_kib"
        )
        for key in (
            "heap_used_bytes",
            "heap_committed_bytes",
            "external_bytes",
            "array_buffers_bytes",
        ):
            metrics[f"app_{key}_at_{label}"] = sample_value(
                report, label, "app", "js", key
            )
            metrics[f"parent_{key}_at_{label}"] = sample_value(
                report, label, "parent", "js", key
            )
    for label in ("after_trigger", "after_1s", "after_5s", "after_10s", "after_26"):
        metrics[f"app_pss_anon_delta_after_2s_to_{label}_kib"] = diff(
            "after_2s", label, "app", "process", "pss_anon_kib"
        )
        metrics[f"app_pss_anon_delta_before_idle_to_{label}_kib"] = diff(
            "before_idle", label, "app", "process", "pss_anon_kib"
        )
        metrics[f"parent_pss_anon_delta_after_2s_to_{label}_kib"] = diff(
            "after_2s", label, "parent", "process", "pss_anon_kib"
        )
        metrics[f"app_heap_used_delta_after_2s_to_{label}_bytes"] = diff(
            "after_2s", label, "app", "js", "heap_used_bytes"
        )
        metrics[f"app_heap_committed_delta_after_2s_to_{label}_bytes"] = diff(
            "after_2s", label, "app", "js", "heap_committed_bytes"
        )
        metrics[f"app_external_delta_after_2s_to_{label}_bytes"] = diff(
            "after_2s", label, "app", "js", "external_bytes"
        )
        metrics[f"app_array_buffers_delta_after_2s_to_{label}_bytes"] = diff(
            "after_2s", label, "app", "js", "array_buffers_bytes"
        )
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
) -> dict:
    trials_by_variant_pass = {}
    for report in trial_reports:
        trials_by_variant_pass[(report["arm"], report["pass"])] = report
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
        "all_gc_interventions_once_in_app_isolate": bool(trial_reports)
        and all(
            all(
                report.get("checks", {}).get(key) is True
                for key in (
                    "trigger_file_written",
                    "trigger_applied_in_app_isolate",
                    "gc_method_global_gc",
                    "gc_invoked_once",
                    "app_after_trigger_one_gc",
                    "parent_never_gcs",
                    "no_exit_gc_increment",
                )
            )
            if report.get("arm") == "gc_intervention"
            else all(
                report.get("checks", {}).get(key) is True
                for key in (
                    "trigger_file_not_written",
                    "trigger_result_absent",
                    "app_never_gcs",
                    "parent_never_gcs",
                    "no_exit_gc_increment",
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
        and all(report.get("checks", {}).get("schedule_ok") is True for report in trial_reports),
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
        intervention = trials_by_variant_pass.get(("gc_intervention", pass_number))
        control = trials_by_variant_pass.get(("control_wait", pass_number))
        if not intervention or not control:
            comparisons[f"pass_{pass_number}"] = {"available": False}
            continue
        im = derived_metrics(intervention)
        cm = derived_metrics(control)
        delta_keys = [
            key
            for key in im
            if key.startswith(("app_pss_anon_delta_", "parent_pss_anon_delta_", "app_heap_used_delta_", "app_heap_committed_delta_", "app_external_delta_", "app_array_buffers_delta_"))
        ]
        deltas = {}
        for key in delta_keys:
            if im.get(key) is None or cm.get(key) is None:
                deltas[key] = None
            else:
                deltas[key] = im[key] - cm[key]
        comparisons[f"pass_{pass_number}"] = {
            "available": True,
            "intervention_trial": intervention["trial_id"],
            "control_trial": control["trial_id"],
            "intervention_metrics": {
                key: im[key] for key in delta_keys
            },
            "control_metrics": {
                key: cm[key] for key in delta_keys
            },
            "intervention_minus_control_delta": deltas,
            "intervention_timings": intervention.get("timings"),
            "control_timings": control.get("timings"),
        }
    summary = {
        "task": "J12 supplementary pre-exit matched 25-turn fenced_ts idle-GC diagnostic",
        "mode": mode,
        "scope": (
            "Supplement confined to j12/ablation; additive files only; earlier "
            "ablation evidence files unchanged; no sibling edits"
        ),
        "question": (
            "Does active app anonymous PSS actually drop after a one-off idle "
            "global.gc() triggered while interactive after turn 25, versus "
            "waiting identically without GC, followed by turn 26 and /exit?"
        ),
        "host": "embedded ozma-js Node24",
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
            "intervention": (
                "trigger.json in private disposable control directory polled "
                "at 25 ms by app isolate only; one global.gc() via --expose-gc; "
                "no trigger file in control arm; no exit GC"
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
        "trial_summaries": [trial_summary(report) for report in trial_reports],
        "derived_metrics_by_trial": {
            report["trial_id"]: derived_metrics(report)
            for report in trial_reports
        },
        "claim_of_benefit": False,
        "intervention_response_summary": (
            "Compare app anonymous PSS and app heap_used at after_2s vs "
            "after_trigger/after_1s/after_5s/after_10s in both arms; deltas "
            "are descriptive for a small matched diagnostic, not a production "
            "claim or proof of a general GC policy benefit."
        ),
        "limitations": [
            "Additive supplement confined to j12/ablation; earlier ablation evidence and sibling files were not modified.",
            "Real untouched Copilot 1.0.63 npm-loader.js on embedded Node 24.22.1, loopback-only synthetic provider, unshare -Urn, disposable HOME/work, no credentials or tools.",
            "Small matched diagnostic (one control repeat per arm in full mode, reversed order) on a shared host; exploratory, not statistical proof or production policy ranking.",
            "A single explicit global.gc() is a diagnostic intervention in the app isolate after turn 25 while interactive and idle; both arms load --expose-gc and the same opt-in preload; normal app is not enabled.",
            "The preload polls private files every 25 ms in both app and parent; this identical polling overhead can itself create small allocations/event-loop activity, and one-off trigger latency includes that polling interval.",
            "Sampled post-GC PSS anon may not return memory to the OS immediately; heap used/committed/external/arrayBuffers describe JS state, while PSS/RSS describe OS mappings and shared pages.",
            "Control arm has no trigger event; its after_trigger anchor is the after_2s sample point, so its +1/+5/+10s offsets are relative to that anchor (intervention anchor is trigger ack); actual offsets are stored.",
            "Only the active terminal app isolate and loader parent are sampled separately; no heap snapshot, allocation trace or summary-quality evaluation.",
            "The trigger file, sample files and preload identity files live only in the private disposable control directory and are removed with it; no raw contents, paths or credentials are stored.",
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
    parser.add_argument("--post-10s", type=float, default=POST_10S)
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)

    network = base.enforce_network_policy()
    package_before = prior.package_fingerprint()
    engine = base.DEFAULT_ENGINE24.resolve(strict=True)
    loader = base.DEFAULT_PACKAGE / "npm-loader.js"
    engine_info = prior.engine_fingerprint()
    if not PROBE.is_file():
        raise SystemExit("missing owned idle probe")

    mode = "smoke" if args.smoke else "full"
    turns = args.turns if args.turns is not None else (1 if args.smoke else TURNS)
    if turns < 1 or args.lines < 1:
        parser.error("turns and lines must be positive")
    if (
        args.before_trigger < 0
        or args.post_1s < 0
        or args.post_5s < 0
        or args.post_10s < 0
    ):
        parser.error("idle schedule durations must be non-negative")
    sequence = SMOKE_SEQUENCE if args.smoke else FULL_SEQUENCE
    results_dir = args.results_dir
    trial_dir = results_dir / (
        "idle_smoke_trials" if args.smoke else "idle_trials"
    )
    results_dir.mkdir(parents=True, exist_ok=True)
    trial_dir.mkdir(parents=True, exist_ok=True)
    schedule = {
        "before_trigger": args.before_trigger,
        "post_trigger_1": args.post_1s,
        "post_trigger_5": args.post_5s,
        "post_trigger_10": args.post_10s,
    }

    trial_reports = []
    for index, (arm, pass_number) in enumerate(sequence, start=1):
        trial_id = f"i{index:02d}"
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
            args.post_10s,
            results_dir,
            trial_dir,
            engine,
            loader,
            network,
        )
        trial_reports.append(report)
        metrics = derived_metrics(report)
        print(
            f"done {trial_id} arm={arm} pass={pass_number} "
            f"completed={report['completed']} failure={report['failure']} "
            f"turns={report['turns_completed']}/{turns + 1} "
            f"app_anon_before={metrics.get('app_pss_anon_kib_at_before_idle')} "
            f"app_anon_after_2s={metrics.get('app_pss_anon_kib_at_after_2s')} "
            f"app_anon_after_trigger={metrics.get('app_pss_anon_kib_at_after_trigger')} "
            f"app_anon_after_1s={metrics.get('app_pss_anon_kib_at_after_1s')} "
            f"app_anon_after_5s={metrics.get('app_pss_anon_kib_at_after_5s')} "
            f"app_anon_after_10s={metrics.get('app_pss_anon_kib_at_after_10s')} "
            f"app_anon_after_26={metrics.get('app_pss_anon_kib_at_after_26')} "
            f"heap_used_after_trigger={metrics.get('app_heap_used_bytes_at_after_trigger')} "
            f"gc={report.get('trigger', {}).get('gc_invoked_count')} "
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
    )
    forbidden = prior.check_no_forbidden_patterns(summary)
    summary["forbidden_pattern_scan"] = {
        "clean": not forbidden,
        "patterns_checked": len(prior.FORBIDDEN_RESULT_PATTERNS),
        "hit_count": len(forbidden),
    }
    if forbidden:
        summary["all_checks_ok"] = False
    summary_name = "idle_smoke_summary.json" if args.smoke else "idle_summary.json"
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
