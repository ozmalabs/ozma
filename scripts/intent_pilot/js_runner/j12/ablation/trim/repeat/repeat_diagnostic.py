#!/usr/bin/env python3
"""J12 trim repeat: does one idle malloc_trim(0) scale and persist at 100 turns?

Confined to j12/ablation/trim/repeat/ (additive only; parent trim and old
ablation evidence are untouched). Reuses the existing parent trim addon and
opt-in preload, pty_engine24.py helpers and embedded Node 24 host with the
real untouched Copilot 1.0.63 npm-loader.js in unshare -Urn, disposable
HOME/work/control and loopback-only synthetic provider.

Same 100-turn x 1000-line fenced_ts workload as earlier engine24 (1M prompt
token limit, 32k output token limit, natural compaction if reached). Two
matched reversed pairs, trim_only vs no_action:
  sequence: trim_only p1, no_action p1, no_action p2, trim_only p2
One diagnostic glibc malloc_trim(0) is triggered only in the active terminal
app child after turn 90, while interactive and idle for 2 s, then turns
91..100 continue and /exit must be clean. No forced GC: --expose-gc is not
passed and no app/parent GC is invoked; preload/addon are opt-in only and
never active in normal code.

Samples before_idle, after_2s, after_action and after every turn 91..100
record sampled whole-tree AND separate app/parent PSS anon/file/PSS/RSS,
heap used/committed, external, arrayBuffers, mallinfo2, process minor/major
fault counters (refault proxy), plus trim duration/latency. Parity of all
100 turn markers, provider requests/responses, bytes and compaction events
is verified across trials. Only bounded sanitized numeric/fixed evidence and
hashes are stored; no raw contents, paths or credentials. No performance
claims and no tuning/additional experiments.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
import time
from pathlib import Path

import pexpect
import psutil

HERE = Path(__file__).resolve().parent
TRIM = HERE.parent
ABLATION = TRIM.parent
JS_RUNNER = HERE.parents[3]
for extra in (
    JS_RUNNER / "session" / "newer",
    ABLATION,
    TRIM,
):
    if str(extra) not in sys.path:
        sys.path.insert(0, str(extra))

import pty_engine24 as base  # noqa: E402
import run_ablation as prior  # noqa: E402
import idle_diagnostic as idle  # noqa: E402
import trim_diagnostic as trim  # noqa: E402

PROBE = trim.PROBE
ADDON = trim.ADDON
NODE_OPTIONS = ["--require", str(PROBE)]
NODE_OPTIONS_REPORT = [
    "--require",
    "j12/ablation/trim/trim_probe.cjs",
]
TOTAL_TURNS = 100
TURNS_BEFORE_IDLE = 90
POST_TURNS = 10
LINES = 1000
SETTLE = 0.02
IDLE_WAIT_S = 2.0
ARM_LIMIT = 600.0
POLL_MS = 25
ARMS = ("trim_only", "no_action")
FULL_SEQUENCE = [
    ("trim_only", 1),
    ("no_action", 1),
    ("no_action", 2),
    ("trim_only", 2),
]
SMOKE_SEQUENCE = [
    ("trim_only", 1),
    ("no_action", 1),
]
MALLINFO_KEYS = trim.MALLINFO_KEYS
JS_NUMERIC_KEYS = trim.JS_NUMERIC_KEYS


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


def proc_faults(pid: int) -> dict | None:
    try:
        text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
    except OSError:
        return None
    close = text.rfind(")")
    if close < 0:
        return None
    parts = text[close + 2 :].split()
    if len(parts) < 10:
        return None
    try:
        minflt = int(parts[7])
        majflt = int(parts[9])
    except ValueError:
        return None
    if minflt < 0 or majflt < 0:
        return None
    return {"minflt": minflt, "majflt": majflt}


def sample_labels(turns_before: int, post_turns: int) -> list[str]:
    return (
        ["before_idle", "after_2s", "after_action"]
        + [f"turn_{t}" for t in range(turns_before + 1, turns_before + post_turns + 1)]
    )


def run_trial(
    trial_id: str,
    trial_index: int,
    arm: str,
    pass_number: int,
    turns_before_idle: int,
    post_turns: int,
    lines: int,
    settle: float,
    idle_wait_s: float,
    arm_limit: float,
    trial_dir: Path,
    engine: Path,
    loader: Path,
    network: dict,
    host_glibc: dict,
) -> dict:
    output_path = trial_dir / f"{trial_id}_{arm}_pass{pass_number}.json"
    partial_path = trial_dir / f"{trial_id}_{arm}_pass{pass_number}.partial.json"
    total_turns = turns_before_idle + post_turns
    expected_labels = sample_labels(turns_before_idle, post_turns)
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
    turns_before_elapsed = None
    idle_phase_elapsed = None
    post_turns_elapsed = None
    after_last_turn_time = None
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

                parent_raw = trim.wait_json_timeout(
                    control_dir / "identity_parent.json",
                    lambda item: isinstance(item, dict)
                    and item.get("schema") == 1,
                    timeout=15,
                )
                app_raw = trim.wait_json_timeout(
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
                    "app": trim.sanitize_identity(
                        app_raw, "app", app_pid, parent_pid, host_glibc
                    ),
                    "parent": trim.sanitize_identity(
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
                        raw = trim.wait_json_timeout(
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
                        sanitized = trim.sanitize_js(raw)
                        if sanitized is None:
                            raise RuntimeError(f"sample_response_invalid_{role}")
                        responses[role] = sanitized
                    sampled_at = time.monotonic()
                    app_proc = idle.smaps_rollup(app_pid)
                    parent_proc = idle.smaps_rollup(parent_pid)
                    app_faults = proc_faults(app_pid)
                    parent_faults = proc_faults(parent_pid)
                    if (
                        app_proc is None
                        or parent_proc is None
                        or app_faults is None
                        or parent_faults is None
                    ):
                        raise RuntimeError("proc_sample_missing")
                    tree_memory = base.whole_tree_memory(proc)
                    return {
                        "label": label,
                        "offset_from_idle_start_s": round(
                            sampled_at - idle_start, 3
                        ),
                        "offset_from_action_anchor_s": round(
                            sampled_at - anchor_time, 3
                        ),
                        "sample_request_wall_s": round(
                            sampled_at - sample_started, 3
                        ),
                        "tree": tree_memory,
                        "app": {
                            "process": {**app_proc, **app_faults},
                            "js": responses["app"],
                        },
                        "parent": {
                            "process": {**parent_proc, **parent_faults},
                            "js": responses["parent"],
                        },
                    }

                child.delaybeforesend = 0.02
                for turn in range(total_turns):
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
                            timeout=min(120.0, max(0.2, remaining)),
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
                                "turn_number": turn + 1,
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
                    if new_requests < 1:
                        if failure is None:
                            failure = "missing_provider_request"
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
                    requests_this_turn = [
                        {
                            "request_marker": item.get("request_marker"),
                            "last_turn": item.get("last_turn"),
                            "request_bytes": item.get("request_bytes"),
                            "response_marker": item.get("response_marker"),
                            "response_bytes": item.get("response_bytes"),
                            "response_generated": item.get("response_generated"),
                        }
                        for item in recent
                    ]
                    rows.append(
                        {
                            "turn_index": turn,
                            "turn_number": turn + 1,
                            "request_marker": request_marker,
                            "request_marker_in_body": request_marker_present,
                            "new_requests": new_requests,
                            "extra_requests_this_turn": extra_this_turn,
                            "completion_request_bytes": record.get(
                                "request_bytes", 0
                            ),
                            "completion_response_bytes": response_bytes,
                            "expected_response_bytes": expected_bytes,
                            "response_bytes_match": response_bytes_match,
                            "response_marker": record.get("response_marker"),
                            "response_marker_ok": response_matched,
                            "visible_marker": expected_marker,
                            "visible_ok": True,
                            "provider_requests_this_turn": requests_this_turn,
                            "tree_pss_anon_kib": mem["pss_anon_kib"],
                            "tree_pss_kib": mem["pss_kib"],
                            "tree_rss_kib": mem["rss_kib"],
                            "tree_processes": mem["processes"],
                        }
                    )
                    marker_checks += 1
                    if turn == turns_before_idle - 1:
                        idle_start = time.monotonic()
                        turns_before_elapsed = round(idle_start - start, 3)
                        samples.append(take_sample("before_idle", idle_start))
                        idle.sleep_until(idle_start + idle_wait_s)
                        samples.append(take_sample("after_2s", idle_start))
                        if arm == "trim_only":
                            app_alive = Path(f"/proc/{app_pid}").exists()
                            parent_alive = Path(f"/proc/{parent_pid}").exists()
                            trigger_path = control_dir / "trigger.json"
                            trigger_start = time.monotonic()
                            idle.atomic_json(
                                trigger_path, {"action": "trim", "pad": 0}
                            )
                            trigger_raw = trim.wait_json_timeout(
                                control_dir / "trigger_result.json",
                                lambda item: isinstance(item, dict)
                                and item.get("schema") == 1
                                and item.get("action") == "trim",
                                timeout=10,
                            )
                            trigger_ack = time.monotonic()
                            if trigger_raw is None:
                                raise RuntimeError("trigger_result_missing")
                            trigger_result = trim.sanitize_trigger_result(
                                trigger_raw
                            )
                            if trigger_result is None:
                                raise RuntimeError("trigger_result_invalid")
                            post_anchor = trigger_ack
                            private_dir_mode_ok = (
                                control_dir.stat().st_mode & 0o777
                            ) == 0o700
                            trigger_info = {
                                "arm": arm,
                                "trigger_file_written": True,
                                "trigger_file_mode_private_dir": private_dir_mode_ok,
                                "trigger_written_after_turn_number": turns_before_idle,
                                "trigger_before_turn_number": turns_before_idle
                                + 1,
                                "trigger_written_after_turn_before_idle": True,
                                "trigger_written_before_resume_turn": True,
                                "app_alive_at_trigger": app_alive,
                                "parent_alive_at_trigger": parent_alive,
                                "trigger_write_to_ack_wall_s": round(
                                    trigger_ack - trigger_start, 3
                                ),
                                "trigger_result": trigger_result,
                                "action": "trim",
                                "action_applied": trigger_result.get("applied"),
                                "trim_applied": trigger_result.get(
                                    "trim_invoked_count"
                                )
                                == 1,
                                "gc_applied": trigger_result.get(
                                    "gc_invoked_count"
                                )
                                != 0,
                                "trim_invoked_count": trigger_result.get(
                                    "trim_invoked_count"
                                ),
                                "gc_invoked_count": trigger_result.get(
                                    "gc_invoked_count"
                                ),
                                "trim_call_ms": trigger_result.get(
                                    "trigger_trim_call_ms"
                                ),
                                "trim_return_code": trigger_result.get(
                                    "trigger_trim_return_code"
                                ),
                                "forced_gc_invoked": False,
                                "post_anchor_definition": "trim_result_ack",
                            }
                        else:
                            if (control_dir / "trigger.json").exists():
                                raise RuntimeError("control_trigger_unexpected")
                            if (control_dir / "trigger_result.json").exists():
                                raise RuntimeError(
                                    "control_trigger_result_unexpected"
                                )
                            post_anchor = time.monotonic()
                            trigger_info = {
                                "arm": arm,
                                "trigger_file_written": False,
                                "trigger_file_absent": True,
                                "trigger_result_absent": True,
                                "action": None,
                                "action_applied": False,
                                "trim_applied": False,
                                "gc_applied": False,
                                "trim_invoked_count": 0,
                                "gc_invoked_count": 0,
                                "trim_call_ms": None,
                                "trim_return_code": None,
                                "forced_gc_invoked": False,
                                "trigger_write_to_ack_wall_s": None,
                                "post_anchor_definition": "after_2s_sample_no_action",
                            }
                        samples.append(take_sample("after_action", post_anchor))
                        if arm == "no_action" and (
                            (control_dir / "trigger.json").exists()
                            or (control_dir / "trigger_result.json").exists()
                        ):
                            raise RuntimeError("control_trigger_appeared_late")
                        idle_phase_elapsed = round(time.monotonic() - idle_start, 3)
                    elif turn >= turns_before_idle:
                        samples.append(
                            take_sample(f"turn_{turn + 1}", post_anchor)
                        )
                    if failure is not None:
                        break
                    if time.monotonic() >= deadline and turn + 1 < total_turns:
                        timed_out = True
                        failure = "arm_deadline_after_turn"
                        break

                if post_anchor is not None:
                    post_turns_elapsed = round(
                        time.monotonic() - post_anchor, 3
                    )
                completed_turns = len(rows)
                if failure is None and completed_turns == total_turns:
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
                if samples:
                    after_last_turn_time = time.monotonic()
                if after_last_turn_time is not None:
                    exit_phase_elapsed = round(
                        time.monotonic() - after_last_turn_time, 3
                    )
                total_wall = round(time.monotonic() - start, 3)
                final_app_raw = idle.read_json(control_dir / "final_app.json")
                final_parent_raw = idle.read_json(
                    control_dir / "final_parent.json"
                )
                final_app = trim.sanitize_js(final_app_raw)
                final_parent = trim.sanitize_js(final_parent_raw)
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
    identity_checks = bool(identity) and all(
        [
            identity.get("app_correct_isolate"),
            identity.get("parent_isolate"),
            identity.get("both_main_thread"),
            identity.get("both_ozma_js_exec"),
            identity.get("app_pid_differs_from_parent"),
            identity.get("app_ppid_is_parent"),
            identity.get("parent_pid_matches_spawned_loader"),
            identity.get("addon_loaded_both"),
            identity.get("addon_glibc_available_both"),
            identity.get("addon_glibc_version_matches_host_both"),
        ]
    )
    sample_labels_ok = [sample["label"] for sample in samples] == expected_labels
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
        trim.all_mallinfo_nonnegative(sample[side]["js"].get("mallinfo2"))
        for sample in samples
        for side in ("app", "parent")
    )
    sample_fields_ok = bool(samples) and all(
        all(
            isinstance(sample["tree"].get(key), int)
            and sample["tree"].get(key) >= 0
            for key in (
                "pss_anon_kib",
                "pss_file_kib",
                "pss_kib",
                "rss_kib",
                "processes",
            )
        )
        and all(
            isinstance(sample[side]["process"].get(key), int)
            and sample[side]["process"].get(key) >= 0
            for side in ("app", "parent")
            for key in (
                "pss_anon_kib",
                "pss_file_kib",
                "pss_kib",
                "rss_kib",
                "minflt",
                "majflt",
            )
        )
        and all(
            isinstance(sample[side]["js"].get(key), int)
            and sample[side]["js"].get(key) >= 0
            for side in ("app", "parent")
            for key in JS_NUMERIC_KEYS
        )
        for sample in samples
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
    schedule_checks = {}
    if sample_labels_ok:
        tolerance = max(0.02, min(0.20, idle_wait_s * 0.2))
        after_2s_label = "after_2s"
        first_post_label = expected_labels[3]
        schedule_checks = {
            "before_idle_offset_small": (
                abs(samples_by_label["before_idle"]["offset_from_idle_start_s"])
                <= 0.5
            ),
            "after_2s_waited": (
                samples_by_label[after_2s_label]["offset_from_idle_start_s"]
                >= idle_wait_s - tolerance
            ),
            "after_action_after_after_2s": (
                samples_by_label["after_action"]["offset_from_idle_start_s"]
                >= samples_by_label[after_2s_label]["offset_from_idle_start_s"]
            ),
            "first_post_turn_after_action": (
                samples_by_label[first_post_label]["offset_from_idle_start_s"]
                >= samples_by_label["after_action"]["offset_from_idle_start_s"]
            ),
        }
    schedule_ok = bool(schedule_checks) and all(schedule_checks.values())
    all_app_gc_counts = {
        label: samples_by_label[label]["app"]["js"]["gc_invoked_count"]
        for label in expected_labels
        if label in samples_by_label
    }
    all_parent_gc_counts = {
        label: samples_by_label[label]["parent"]["js"]["gc_invoked_count"]
        for label in expected_labels
        if label in samples_by_label
    }
    app_trim_counts = {
        label: samples_by_label[label]["app"]["js"]["trim_invoked_count"]
        for label in expected_labels
        if label in samples_by_label
    }
    parent_trim_counts = {
        label: samples_by_label[label]["parent"]["js"]["trim_invoked_count"]
        for label in expected_labels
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
        trim.all_mallinfo_nonnegative(final_app.get("mallinfo2"))
        if final_app
        else False
    ) and (
        trim.all_mallinfo_nonnegative(final_parent.get("mallinfo2"))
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
    no_forced_gc_checks = {
        "no_expose_gc_node_option": "--expose-gc" not in NODE_OPTIONS_REPORT
        and "--expose-gc" not in NODE_OPTIONS,
        "no_gc_in_any_sample": all(
            value == 0 for value in all_app_gc_counts.values()
        )
        and all(value == 0 for value in all_parent_gc_counts.values()),
        "final_gc_counts_zero": final_app_gc == 0 and final_parent_gc == 0,
        "trigger_gc_count_zero": trigger_info.get("gc_invoked_count") == 0,
    }
    if arm == "trim_only":
        action_checks = {
            "trigger_file_written": trigger_info.get(
                "trigger_file_written"
            )
            is True
            and trigger_info.get("trigger_file_mode_private_dir") is True,
            "trigger_after_turn_before_idle": trigger_info.get(
                "trigger_written_after_turn_before_idle"
            )
            is True
            and trigger_info.get("trigger_written_after_turn_number")
            == turns_before_idle,
            "trigger_before_resume_turn": trigger_info.get(
                "trigger_written_before_resume_turn"
            )
            is True
            and trigger_info.get("trigger_before_turn_number")
            == turns_before_idle + 1,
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
            "trim_invoked_once": bool(trigger_result)
            and trigger_result.get("trim_invoked_count") == 1,
            "gc_not_invoked": bool(trigger_result)
            and trigger_result.get("gc_invoked_count") == 0
            and trigger_result.get("trigger_gc_method") is None
            and trigger_result.get("mallinfo2_after_gc") is None,
            "trim_return_nonnegative": bool(trigger_result)
            and isinstance(trigger_result.get("trigger_trim_return_code"), int)
            and trigger_result.get("trigger_trim_return_code") >= 0,
            "trim_duration_and_latency_recorded": bool(trigger_result)
            and isinstance(
                trigger_result.get("trigger_trim_call_ms"), (int, float)
            )
            and trigger_result.get("trigger_trim_call_ms") >= 0
            and isinstance(
                trigger_info.get("trigger_write_to_ack_wall_s"), (int, float)
            )
            and trigger_info.get("trigger_write_to_ack_wall_s") >= 0,
            "app_before_action_zero_counts": all(
                all_app_gc_counts.get(label) == 0
                and app_trim_counts.get(label) == 0
                for label in ("before_idle", "after_2s")
            ),
            "app_after_action_trim_once_no_gc": all(
                all_app_gc_counts.get(label) == 0
                and app_trim_counts.get(label) == 1
                for label in expected_labels[2:]
                if label in app_trim_counts
            ),
            "parent_never_gcs_or_trims": all(
                value == 0 for value in all_parent_gc_counts.values()
            )
            and all(value == 0 for value in parent_trim_counts.values()),
            "final_app_counts": final_app_gc == 0 and final_app_trim == 1,
            "final_parent_counts": final_parent_gc == 0
            and final_parent_trim == 0,
            "no_exit_action_increment": final_app_gc
            == all_app_gc_counts.get(expected_labels[-1])
            and final_app_trim == app_trim_counts.get(expected_labels[-1]),
        }
    else:
        action_checks = {
            "trigger_file_not_written": trigger_info.get(
                "trigger_file_written"
            )
            is False
            and trigger_info.get("trigger_file_absent") is True,
            "trigger_result_absent": trigger_info.get("trigger_result_absent")
            is True,
            "no_action_applied": trigger_info.get("action_applied") is False,
            "app_never_gcs_or_trims": all(
                value == 0 for value in all_app_gc_counts.values()
            )
            and all(value == 0 for value in app_trim_counts.values()),
            "parent_never_gcs_or_trims": all(
                value == 0 for value in all_parent_gc_counts.values()
            )
            and all(value == 0 for value in parent_trim_counts.values()),
            "final_app_counts_zero": final_app_gc == 0
            and final_app_trim == 0,
            "final_parent_counts_zero": final_parent_gc == 0
            and final_parent_trim == 0,
            "no_exit_action_increment": final_app_gc
            == all_app_gc_counts.get(expected_labels[-1])
            and final_app_trim == app_trim_counts.get(expected_labels[-1]),
        }
    trigger_snapshots_ok = bool(final_mallinfo_ok and final_addon_ok)
    if trigger_result is not None:
        trigger_snapshots_ok = trigger_snapshots_ok and all(
            snapshot is None or trim.all_mallinfo_nonnegative(snapshot)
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
        and len(rows) == total_turns
        and marker_checks == total_turns
        and matched_responses == total_turns
        and request_marker_ok
        and response_marker_ok
        and response_lengths_ok
        and visible_marker_ok
        and provider_request_total == provider_response_total
        and provider_request_total >= total_turns
        and close_clean
        and close_method == "/exit"
        and exit_status == 0
        and signalstatus is None
        and identity_checks
        and sample_labels_ok
        and sample_roles_ok
        and sample_mallinfo_nonnegative
        and sample_fields_ok
        and sample_addon_available
        and schedule_ok
        and trigger_snapshots_ok
        and all(no_forced_gc_checks.values())
        and all(action_checks.values())
    )
    completed = workload_completed
    if failure is None and not completed:
        failure = "completion_check_failed"
    trial_checks = {
        "all_100_markers_verified": marker_checks == total_turns
        and len(rows) == total_turns
        and all(row["visible_ok"] for row in rows),
        "all_completion_responses_matched": matched_responses == total_turns,
        "all_provider_requests_have_responses": provider_request_total
        == provider_response_total
        and provider_request_total >= total_turns,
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
        "sample_fields_nonnegative": sample_fields_ok,
        "schedule_ok": schedule_ok,
        "schedule_checks": schedule_checks,
        "no_forced_gc": all(no_forced_gc_checks.values()),
        **no_forced_gc_checks,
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
        "turns_requested": total_turns,
        "turns_before_idle": turns_before_idle,
        "post_turns": post_turns,
        "lines_per_response": lines,
        "settle_s": settle,
        "idle_wait_s": idle_wait_s,
        "arm_limit_seconds": arm_limit,
        "expected_sample_labels": expected_labels,
        "node_options": NODE_OPTIONS_REPORT,
        "forced_gc_configured": False,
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
            for turn in range(total_turns)
            if not any(
                row["turn_index"] == turn and row["visible_ok"] for row in rows
            )
        ],
        "provider_request_count": provider_request_total,
        "server_response_count": provider_response_total,
        "matched_completion_responses": matched_responses,
        "extra_provider_request_count": extra_request_count,
        "extra_provider_request_turns": extra_request_turns,
        "request_markers_in_provider_bodies": request_marker_ok,
        "response_markers_in_server_responses": response_marker_ok,
        "response_lengths_ok": response_lengths_ok,
        "timings": {
            "turns_before_idle_elapsed_s": turns_before_elapsed,
            "idle_phase_elapsed_s": idle_phase_elapsed,
            "post_turns_elapsed_s": post_turns_elapsed,
            "trim_wall_s": trigger_info.get("trigger_write_to_ack_wall_s"),
            "trim_call_ms": trigger_info.get("trim_call_ms"),
            "gc_call_ms": None,
            "exit_phase_elapsed_s": exit_phase_elapsed,
            "total_wall_s": total_wall,
        },
        "identity": identity,
        "trigger": trigger_info,
        "samples": samples,
        "app_gc_invoked_counts_by_label": all_app_gc_counts,
        "app_trim_invoked_counts_by_label": app_trim_counts,
        "parent_gc_invoked_counts_by_label": all_parent_gc_counts,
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
            "compaction_event_types": state["compaction_event_types"],
            "compaction_event_counts": state["compaction_event_counts"],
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
            if namespace == "tree":
                return sample.get("tree", {}).get(key)
            value = sample.get(side, {}).get(namespace, {})
            if not isinstance(value, dict):
                return None
            if namespace == "js":
                return value.get(key)
            return value.get(key)
    return None


def sample_mallinfo(report: dict, label: str, side: str, key: str):
    for sample in report.get("samples", []):
        if sample.get("label") == label:
            return (
                sample.get(side, {})
                .get("js", {})
                .get("mallinfo2", {})
                .get(key)
            )
    return None


def derived_metrics(report: dict) -> dict:
    labels = report.get("expected_sample_labels", [])
    metrics = {}
    for label in labels:
        for key in ("pss_anon_kib", "pss_file_kib", "pss_kib", "rss_kib", "processes"):
            metrics[f"tree_{key}_at_{label}"] = sample_value(
                report, label, "", "tree", key
            )
        for side in ("app", "parent"):
            for key in (
                "pss_anon_kib",
                "pss_file_kib",
                "pss_kib",
                "rss_kib",
                "minflt",
                "majflt",
            ):
                metrics[f"{side}_{key}_at_{label}"] = sample_value(
                    report, label, side, "process", key
                )
            for key in (
                "heap_used_bytes",
                "heap_committed_bytes",
                "external_bytes",
                "array_buffers_bytes",
                "rss_bytes",
            ):
                metrics[f"{side}_{key}_at_{label}"] = sample_value(
                    report, label, side, "js", key
                )
            for key in MALLINFO_KEYS:
                metrics[f"{side}_mallinfo2_{key}_at_{label}"] = sample_mallinfo(
                    report, label, side, key
                )
    post_labels = labels[3:]
    for label in ["after_action"] + post_labels:
        for side in ("app", "parent"):
            metrics[f"{side}_pss_anon_delta_after_2s_to_{label}_kib"] = (
                (sample_value(report, label, side, "process", "pss_anon_kib") or 0)
                - (
                    sample_value(
                        report, "after_2s", side, "process", "pss_anon_kib"
                    )
                    or 0
                )
            )
            metrics[f"{side}_minflt_delta_after_2s_to_{label}"] = (
                (sample_value(report, label, side, "process", "minflt") or 0)
                - (
                    sample_value(report, "after_2s", side, "process", "minflt")
                    or 0
                )
            )
            metrics[f"{side}_majflt_delta_after_2s_to_{label}"] = (
                (sample_value(report, label, side, "process", "majflt") or 0)
                - (
                    sample_value(report, "after_2s", side, "process", "majflt")
                    or 0
                )
            )
        metrics[f"tree_pss_anon_delta_after_2s_to_{label}_kib"] = (
            (sample_value(report, label, "", "tree", "pss_anon_kib") or 0)
            - (
                sample_value(report, "after_2s", "", "tree", "pss_anon_kib")
                or 0
            )
        )
    prev_label = "after_action"
    for label in post_labels:
        for side in ("app", "parent"):
            metrics[f"{side}_minflt_delta_{prev_label}_to_{label}"] = (
                (sample_value(report, label, side, "process", "minflt") or 0)
                - (
                    sample_value(
                        report, prev_label, side, "process", "minflt"
                    )
                    or 0
                )
            )
            metrics[f"{side}_majflt_delta_{prev_label}_to_{label}"] = (
                (sample_value(report, label, side, "process", "majflt") or 0)
                - (
                    sample_value(
                        report, prev_label, side, "process", "majflt"
                    )
                    or 0
                )
            )
        prev_label = label
    if post_labels:
        last = post_labels[-1]
        for side in ("app", "parent"):
            metrics[f"{side}_minflt_delta_after_action_to_{last}"] = (
                (sample_value(report, last, side, "process", "minflt") or 0)
                - (
                    sample_value(
                        report, "after_action", side, "process", "minflt"
                    )
                    or 0
                )
            )
            metrics[f"{side}_majflt_delta_after_action_to_{last}"] = (
                (sample_value(report, last, side, "process", "majflt") or 0)
                - (
                    sample_value(
                        report, "after_action", side, "process", "majflt"
                    )
                    or 0
                )
            )
        metrics["tree_pss_anon_delta_after_action_to_last_turn_kib"] = (
            (sample_value(report, last, "", "tree", "pss_anon_kib") or 0)
            - (
                sample_value(report, "after_action", "", "tree", "pss_anon_kib")
                or 0
            )
        )
        metrics["app_pss_anon_delta_after_action_to_last_turn_kib"] = (
            (sample_value(report, last, "app", "process", "pss_anon_kib") or 0)
            - (
                sample_value(
                    report, "after_action", "app", "process", "pss_anon_kib"
                )
                or 0
            )
        )
    metrics["trigger"] = {
        key: report.get("trigger", {}).get(key)
        for key in (
            "action",
            "trigger_file_written",
            "action_applied",
            "trim_invoked_count",
            "gc_invoked_count",
            "trim_call_ms",
            "trim_return_code",
            "trigger_write_to_ack_wall_s",
        )
    }
    metrics["timings"] = report.get("timings")
    return metrics


def build_summary(
    mode: str,
    turns_before_idle: int,
    post_turns: int,
    lines: int,
    idle_wait_s: float,
    sequence: list,
    trial_reports: list[dict],
    network: dict,
    package_before: dict,
    package_after: dict,
    engine: dict,
    host_glibc: dict,
    addon_info: dict,
) -> dict:
    total_turns = turns_before_idle + post_turns
    labels = sample_labels(turns_before_idle, post_turns)
    by_arm_pass = {
        (report["arm"], report["pass"]): report for report in trial_reports
    }
    # Cross-trial parity of every turn's request/response evidence.
    parity_fields = (
        "turn_index",
        "turn_number",
        "request_marker",
        "visible_marker",
        "new_requests",
        "extra_requests_this_turn",
        "completion_request_bytes",
        "completion_response_bytes",
        "expected_response_bytes",
        "response_bytes_match",
        "response_marker",
        "response_marker_ok",
        "visible_ok",
        "provider_requests_this_turn",
    )
    parity_ok = True
    parity_mismatch = None
    reference_rows = trial_reports[0].get("rows", []) if trial_reports else []
    for report in trial_reports[1:]:
        rows = report.get("rows", [])
        if len(rows) != len(reference_rows):
            parity_ok = False
            parity_mismatch = {
                "trial_id": report.get("trial_id"),
                "reason": "row_count_mismatch",
            }
            break
        for ref_row, row in zip(reference_rows, rows):
            for field in parity_fields:
                if ref_row.get(field) != row.get(field):
                    parity_ok = False
                    parity_mismatch = {
                        "trial_id": report.get("trial_id"),
                        "turn_number": row.get("turn_number"),
                        "field": field,
                    }
                    break
            if not parity_ok:
                break
        if not parity_ok:
            break
    request_totals_equal = len({r.get("provider_request_count") for r in trial_reports}) == 1
    response_totals_equal = len({r.get("server_response_count") for r in trial_reports}) == 1
    extra_turns_equal = len(
        {
            json.dumps(r.get("extra_provider_request_turns"), sort_keys=True)
            for r in trial_reports
        }
    ) == 1
    compaction_counts_equal = len(
        {
            json.dumps(
                r.get("workspace", {}).get("compaction_event_counts", {}),
                sort_keys=True,
            )
            for r in trial_reports
        }
    ) == 1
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
        "all_100_markers_verified": bool(trial_reports)
        and all(
            report.get("observed_output_markers") == total_turns
            and not report.get("missing_markers")
            and len(report.get("rows", [])) == total_turns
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
        "all_no_forced_gc": bool(trial_reports)
        and all(
            report.get("checks", {}).get("no_forced_gc") is True
            and report.get("forced_gc_configured") is False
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
                        "app_never_gcs_or_trims",
                        "parent_never_gcs_or_trims",
                        "no_exit_action_increment",
                    )
                    if report.get("arm") == "no_action"
                    else (
                        "trigger_file_written",
                        "trigger_after_turn_before_idle",
                        "trigger_before_resume_turn",
                        "action_applied_trim_in_app_isolate",
                        "trim_invoked_once",
                        "gc_not_invoked",
                        "trim_return_nonnegative",
                        "trim_duration_and_latency_recorded",
                        "app_after_action_trim_once_no_gc",
                        "parent_never_gcs_or_trims",
                        "no_exit_action_increment",
                    )
                )
            )
            for report in trial_reports
        ),
        "all_samples_complete_and_isolated": bool(trial_reports)
        and all(
            report.get("checks", {}).get("sample_labels_complete") is True
            and report.get("checks", {}).get("sample_roles_and_isolates_ok")
            is True
            and report.get("checks", {}).get("sample_fields_nonnegative")
            is True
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
        "parity_rows_requests_responses_bytes": parity_ok,
        "parity_provider_request_totals": request_totals_equal,
        "parity_server_response_totals": response_totals_equal,
        "parity_extra_request_turns": extra_turns_equal,
        "parity_compaction_event_counts": compaction_counts_equal,
        "package_and_engine_unchanged": package_before == package_after,
    }
    passes = sorted({report["pass"] for report in trial_reports})
    matched_pairs = {}
    for pass_number in passes:
        trim_report = by_arm_pass.get(("trim_only", pass_number))
        control_report = by_arm_pass.get(("no_action", pass_number))
        if not trim_report or not control_report:
            matched_pairs[f"pass_{pass_number}"] = {"available": False}
            continue
        trim_metrics = derived_metrics(trim_report)
        ctrl_metrics = derived_metrics(control_report)
        post_labels = labels[3:]
        series = {}
        trim_baselines = {
            "tree": trim_metrics.get("tree_pss_anon_kib_at_after_2s"),
            "app": trim_metrics.get("app_pss_anon_kib_at_after_2s"),
            "parent": trim_metrics.get("parent_pss_anon_kib_at_after_2s"),
        }
        control_baselines = {
            "tree": ctrl_metrics.get("tree_pss_anon_kib_at_after_2s"),
            "app": ctrl_metrics.get("app_pss_anon_kib_at_after_2s"),
            "parent": ctrl_metrics.get("parent_pss_anon_kib_at_after_2s"),
        }
        for label in ["after_action"] + post_labels:
            series[label] = {}
            for side, field, prefix in (
                ("tree_pss_anon", "tree_pss_anon_kib", "tree"),
                ("app_pss_anon", "app_pss_anon_kib", "app"),
                ("parent_pss_anon", "parent_pss_anon_kib", "parent"),
            ):
                tv = trim_metrics.get(f"{prefix}_pss_anon_kib_at_{label}")
                cv = ctrl_metrics.get(f"{prefix}_pss_anon_kib_at_{label}")
                if tv is not None and cv is not None:
                    series[label][f"{side}_trim_kib"] = tv
                    series[label][f"{side}_control_kib"] = cv
                    series[label][f"{side}_trim_minus_control_kib"] = tv - cv
                    series[label][f"{side}_savings_control_minus_trim_kib"] = cv - tv
                    if trim_baselines.get(prefix) is not None:
                        series[label][
                            f"{side}_trim_own_delta_from_after_2s_kib"
                        ] = tv - trim_baselines[prefix]
                        series[label][
                            f"{side}_trim_own_release_from_after_2s_kib"
                        ] = trim_baselines[prefix] - tv
                    if control_baselines.get(prefix) is not None:
                        series[label][
                            f"{side}_control_own_delta_from_after_2s_kib"
                        ] = cv - control_baselines[prefix]
        first_post = post_labels[0] if post_labels else None
        last_post = post_labels[-1] if post_labels else None
        persistence = {}
        if first_post and last_post:
            for side, prefix in (
                ("tree_pss_anon", "tree"),
                ("app_pss_anon", "app"),
            ):
                trim_initial_release = series["after_action"].get(
                    f"{side}_trim_own_release_from_after_2s_kib"
                )
                trim_last_release = series[last_post].get(
                    f"{side}_trim_own_release_from_after_2s_kib"
                )
                control_initial_change = series["after_action"].get(
                    f"{side}_control_own_delta_from_after_2s_kib"
                )
                control_last_change = series[last_post].get(
                    f"{side}_control_own_delta_from_after_2s_kib"
                )
                matched_after_action = series["after_action"].get(
                    f"{side}_trim_minus_control_kib"
                )
                matched_last_turn = series[last_post].get(
                    f"{side}_trim_minus_control_kib"
                )
                own_ratio = (
                    trim_last_release / trim_initial_release
                    if trim_initial_release not in (None, 0)
                    else None
                )
                persistence[side] = {
                    "trim_after_2s_kib": trim_baselines.get(prefix),
                    "trim_after_action_kib": series["after_action"].get(
                        f"{side}_trim_kib"
                    ),
                    "trim_last_turn_kib": series[last_post].get(
                        f"{side}_trim_kib"
                    ),
                    "trim_initial_release_after_action_kib": trim_initial_release,
                    "trim_own_release_at_last_turn_kib": trim_last_release,
                    "trim_own_release_ratio_last_to_after_action": round(
                        own_ratio, 4
                    )
                    if own_ratio is not None
                    else None,
                    "control_after_2s_kib": control_baselines.get(prefix),
                    "control_after_action_kib": series["after_action"].get(
                        f"{side}_control_kib"
                    ),
                    "control_last_turn_kib": series[last_post].get(
                        f"{side}_control_kib"
                    ),
                    "control_own_change_after_action_kib": control_initial_change,
                    "control_own_change_last_turn_kib": control_last_change,
                    "matched_trim_minus_control_after_action_kib": matched_after_action,
                    "matched_trim_minus_control_last_turn_kib": matched_last_turn,
                    "matched_still_lower_than_control_at_last_turn": (
                        matched_last_turn < 0
                        if matched_last_turn is not None
                        else None
                    ),
                    "savings_after_action_kib": -matched_after_action
                    if matched_after_action is not None
                    else None,
                    "savings_at_last_turn_kib": -matched_last_turn
                    if matched_last_turn is not None
                    else None,
                }
        refaults = {}
        for side in ("app", "parent"):
            refaults[side] = {
                "minflt_delta_after_2s_to_after_action": trim_metrics.get(
                    f"{side}_minflt_delta_after_2s_to_after_action"
                ),
                "control_minflt_delta_after_2s_to_after_action": ctrl_metrics.get(
                    f"{side}_minflt_delta_after_2s_to_after_action"
                ),
                "minflt_delta_after_action_to_last_turn": trim_metrics.get(
                    f"{side}_minflt_delta_after_action_to_{last_post}"
                )
                if last_post
                else None,
                "control_minflt_delta_after_action_to_last_turn": ctrl_metrics.get(
                    f"{side}_minflt_delta_after_action_to_{last_post}"
                )
                if last_post
                else None,
                "majflt_delta_after_2s_to_after_action": trim_metrics.get(
                    f"{side}_majflt_delta_after_2s_to_after_action"
                ),
                "control_majflt_delta_after_2s_to_after_action": ctrl_metrics.get(
                    f"{side}_majflt_delta_after_2s_to_after_action"
                ),
                "majflt_delta_after_action_to_last_turn": trim_metrics.get(
                    f"{side}_majflt_delta_after_action_to_{last_post}"
                )
                if last_post
                else None,
                "control_majflt_delta_after_action_to_last_turn": ctrl_metrics.get(
                    f"{side}_majflt_delta_after_action_to_{last_post}"
                )
                if last_post
                else None,
            }
        matched_pairs[f"pass_{pass_number}"] = {
            "available": True,
            "trim_trial": trim_report["trial_id"],
            "control_trial": control_report["trial_id"],
            "trim_trigger": trim_metrics.get("trigger"),
            "control_trigger": ctrl_metrics.get("trigger"),
            "trim_timings": trim_metrics.get("timings"),
            "control_timings": ctrl_metrics.get("timings"),
            "series_after_action_and_turns": series,
            "persistence": persistence,
            "refaults": refaults,
        }
    # Descriptive per-arm aggregate across passes.
    arm_aggregates = {}
    for arm in ARMS:
        reports = [r for r in trial_reports if r.get("arm") == arm]
        if not reports:
            continue
        agg = {"trials": [r["trial_id"] for r in reports]}
        for label in labels:
            for field, side, namespace in (
                ("tree_pss_anon_kib", "", "tree"),
                ("app_pss_anon_kib", "app", "process"),
                ("parent_pss_anon_kib", "parent", "process"),
                ("app_heap_used_bytes", "app", "js"),
                ("app_heap_committed_bytes", "app", "js"),
                ("app_external_bytes", "app", "js"),
                ("app_array_buffers_bytes", "app", "js"),
                ("app_minflt", "app", "process"),
                ("app_majflt", "app", "process"),
            ):
                key = "pss_anon_kib" if field.endswith("_pss_anon_kib") else (
                    "minflt" if field == "app_minflt" else (
                        "majflt" if field == "app_majflt" else field
                    )
                )
                values = [
                    sample_value(r, label, side, namespace, key)
                    for r in reports
                ]
                values = [v for v in values if isinstance(v, (int, float))]
                agg[f"{field}_mean_at_{label}"] = (
                    sum(values) / len(values) if values else None
                )
        arm_aggregates[arm] = agg
    summary = {
        "task": "J12 trim repeat: 100-turn scale and 10-turn persistence of one idle malloc_trim(0)",
        "mode": mode,
        "scope": (
            "Additive followup confined to j12/ablation/trim/repeat; parent "
            "trim and old ablation evidence untouched; no sibling edits"
        ),
        "question": (
            "Does one diagnostic glibc malloc_trim(0) after turn 90 at idle "
            "scale in the 100-turn workload and do resident savings persist "
            "across turns 91..100, with refaults and trim latency recorded?"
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
            "turns_before_idle": turns_before_idle,
            "post_turns": post_turns,
            "total_turns": total_turns,
            "lines_per_response": lines,
            "response_variant": "fenced_ts (pty_engine24 synthetic_reply)",
            "sample_labels": labels,
            "idle_wait_s": idle_wait_s,
            "action": (
                "one trim_only trigger after turn before_idle while interactive "
                "and idle; no_action no trigger; no forced GC/expose-gc; no "
                "automatic load/exit action"
            ),
            "node_options": NODE_OPTIONS_REPORT,
            "forced_gc_configured": False,
            "instrumentation": (
                "parent trim_probe.cjs + ozma_trim.node reused read-only; "
                "private-file request/trigger polling at 25 ms; only app "
                "isolate applies trim; parent passive"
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
        "parity": {
            "rows_equal_across_all_trials": parity_ok,
            "first_mismatch": parity_mismatch,
            "provider_request_totals": sorted(
                {r.get("provider_request_count") for r in trial_reports}
            ),
            "server_response_totals": sorted(
                {r.get("server_response_count") for r in trial_reports}
            ),
            "extra_request_turns": trial_reports[0].get(
                "extra_provider_request_turns"
            )
            if trial_reports
            else [],
            "compaction_event_counts": trial_reports[0]
            .get("workspace", {})
            .get("compaction_event_counts")
            if trial_reports
            else {},
        },
        "matched_pairs_trim_vs_no_action": matched_pairs,
        "arm_aggregates_descriptive": arm_aggregates,
        "trial_summaries": [trial_summary(report) for report in trial_reports],
        "derived_metrics_by_trial": {
            report["trial_id"]: derived_metrics(report)
            for report in trial_reports
        },
        "claim_of_benefit": False,
        "performance_claims": False,
        "no_tuning_or_additional_experiments": True,
        "interpretation": (
            "Descriptive matched-pair diagnostic only. Compare trim_only "
            "minus no_action tree/app PSS anon across after_action and turns "
            "91..100, plus refault (process minflt/majflt) deltas and trim "
            "duration/latency. Report whether resident savings are transient "
            "or persist; no tuning, extra experiments or performance claim."
        ),
        "limitations": [
            "Additive followup confined to j12/ablation/trim/repeat; parent trim files, results and sibling files were not modified.",
            "Real untouched Copilot 1.0.63 npm-loader.js on embedded Node 24.22.1, 1M prompt-token/32k output-token limits, loopback-only synthetic provider, unshare -Urn, disposable HOME/work/control, no credentials/tools.",
            "Small matched diagnostic (two reversed pairs, one trial per arm/pair) on a shared host; descriptive only, no statistical significance or performance claim.",
            "Trim probe/addon reused read-only from parent trim; opt-in only via OZMA_J12_TRIM_PROBE=1/private directory; no --expose-gc and no forced GC in either arm; normal app never enabled.",
            "One explicit malloc_trim(0) in app isolate after the configured pre-idle turn (90 in full) at 2 s idle; no action or GC at load/exit; parent passive control.",
            "Refaults are approximated by monotonic process minor/major fault counters from /proc/<pid>/stat deltas, not page-level tracing; both zero/nonnegative counters are stored.",
            "PSS/RSS sampled from smaps_rollup and mallinfo2 describes glibc arenas only; mmap/native/V8/non-arena storage and shared pages are not separated beyond app/tree/parent fields.",
            "25 ms private-file polling is identical in both arms; trim latency includes polling interval while trim_call_ms is the addon call duration.",
            "No raw reply/request text, paths or credentials are stored; private control files live only in the disposable root and are removed with it.",
        ],
    }
    return summary


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--turns-before-idle", type=int, default=None)
    parser.add_argument("--post-turns", type=int, default=None)
    parser.add_argument("--lines", type=int, default=LINES)
    parser.add_argument("--settle", type=float, default=SETTLE)
    parser.add_argument("--idle-wait", type=float, default=IDLE_WAIT_S)
    parser.add_argument("--arm-limit", type=float, default=ARM_LIMIT)
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)

    network = base.enforce_network_policy()
    package_before = prior.package_fingerprint()
    engine = base.DEFAULT_ENGINE24.resolve(strict=True)
    loader = base.DEFAULT_PACKAGE / "npm-loader.js"
    engine_info = prior.engine_fingerprint()
    host_glibc = trim.host_glibc_info()
    addon_info = trim.addon_fingerprint()
    if not PROBE.is_file():
        raise SystemExit("missing reused trim probe")
    if not ADDON.is_file():
        raise SystemExit("missing reused trim addon")
    if not host_glibc["glibc_available"]:
        raise SystemExit("glibc not available")

    mode = "smoke" if args.smoke else "full"
    turns_before_idle = (
        args.turns_before_idle
        if args.turns_before_idle is not None
        else (1 if args.smoke else TURNS_BEFORE_IDLE)
    )
    post_turns = (
        args.post_turns
        if args.post_turns is not None
        else (2 if args.smoke else POST_TURNS)
    )
    if turns_before_idle < 1 or post_turns < 1 or args.lines < 1:
        parser.error("turns and lines must be positive")
    if args.idle_wait < 0:
        parser.error("idle-wait must be non-negative")
    sequence = SMOKE_SEQUENCE if args.smoke else FULL_SEQUENCE
    results_dir = args.results_dir
    trial_dir = results_dir / (
        "repeat_smoke_trials" if args.smoke else "repeat_trials"
    )
    results_dir.mkdir(parents=True, exist_ok=True)
    trial_dir.mkdir(parents=True, exist_ok=True)
    trial_reports = []
    for index, (arm, pass_number) in enumerate(sequence, start=1):
        trial_id = f"q{index:02d}"
        print(
            f"start {trial_id} arm={arm} pass={pass_number} "
            f"turns_before={turns_before_idle} post={post_turns} "
            f"lines={args.lines}",
            flush=True,
        )
        report = run_trial(
            trial_id,
            index,
            arm,
            pass_number,
            turns_before_idle,
            post_turns,
            args.lines,
            args.settle,
            args.idle_wait,
            args.arm_limit,
            trial_dir,
            engine,
            loader,
            network,
            host_glibc,
        )
        trial_reports.append(report)
        metrics = derived_metrics(report)
        first_post_label = f"turn_{turns_before_idle + 1}"
        last_label = f"turn_{turns_before_idle + post_turns}"
        print(
            f"done {trial_id} arm={arm} pass={pass_number} "
            f"completed={report['completed']} failure={report['failure']} "
            f"turns={report['turns_completed']}/{turns_before_idle + post_turns} "
            f"tree_anon_2s={metrics.get('tree_pss_anon_kib_at_after_2s')} "
            f"tree_anon_action={metrics.get('tree_pss_anon_kib_at_after_action')} "
            f"tree_anon_{first_post_label.split('_')[-1]}={metrics.get(f'tree_pss_anon_kib_at_{first_post_label}')} "
            f"tree_anon_{last_label.split('_')[-1]}={metrics.get(f'tree_pss_anon_kib_at_{last_label}')} "
            f"app_anon_2s={metrics.get('app_pss_anon_kib_at_after_2s')} "
            f"app_anon_action={metrics.get('app_pss_anon_kib_at_after_action')} "
            f"app_anon_{first_post_label.split('_')[-1]}={metrics.get(f'app_pss_anon_kib_at_{first_post_label}')} "
            f"app_anon_{last_label.split('_')[-1]}={metrics.get(f'app_pss_anon_kib_at_{last_label}')} "
            f"trim_code={report.get('trigger', {}).get('trim_return_code')} "
            f"trim_ms={report.get('timings', {}).get('trim_call_ms')} "
            f"trim_wall_s={report.get('timings', {}).get('trim_wall_s')}",
            flush=True,
        )
    package_after = prior.package_fingerprint()
    summary = build_summary(
        mode,
        turns_before_idle,
        post_turns,
        args.lines,
        args.idle_wait,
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
    summary_name = "repeat_smoke_summary.json" if args.smoke else "repeat_summary.json"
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
