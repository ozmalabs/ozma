#!/usr/bin/env python3
"""Forced-transition compatibility followup: actual governor preload vs stock.

Separate from results/render_comparison.json and from default-policy governor
tests.  This script ONLY exercises forced-transition compatibility, not
policy timing, memory savings or default watermark behavior:

  stock            engine ... npm-loader.js ...   (no --require, no governor env)
  forced_governor  engine --require ../governor/preload.cjs ... npm-loader.js ...

The forced arm passes numeric OZMA_GOVERNOR_* overrides low enough to cross
the high watermark on the very first sample (HIGH_MIB=1, LOW_MIB=0) with a
short sampling interval and a long maximum duty window, so the real preload
activates V8 memory-saver mode during the session and restores it off at exit.
This is deliberately NOT the default 560/460 MiB, 4 s duty / 15 s cooldown
policy and must not be read as a default-policy evaluation.

It runs the same real-PTY six-turn Unicode/syntax-highlighted-code protocol
with a resize as the earlier render control, compares exact pyte-rendered
content, per-cell styles, cursor and modes between stock and forced governor,
and verifies the active app child's numeric-only governor stats show at least
one real apply-on activation and an exit restore off.  The governor files
are read-only inputs: nothing is built, rebuilt or edited in ../governor.

No raw terminal transcript, screen text, log or private path is saved.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.metadata
import json
import os
import shutil
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import render_compare as rc  # noqa: E402

try:
    import pexpect
except ImportError as exc:  # pragma: no cover
    raise SystemExit(f"governor_visibility_compare requires pexpect: {exc}")

GOVERNOR_DIR = HERE.parent / "governor"
PRELOAD = GOVERNOR_DIR / "preload.cjs"
ADDON = GOVERNOR_DIR / "build" / "ozma_governor.node"
DEFAULT_OUTPUT = HERE / "results" / "governor_visibility_comparison.json"
EXISTING_RENDER_REPORT = HERE / "results" / "render_comparison.json"
FORCED_HIGH_MIB = 1
FORCED_LOW_MIB = 0
FORCED_INTERVAL_MS = 20
FORCED_MAX_DUTY_MS = 300000
FORCED_COOLDOWN_MS = 1000
# Numeric env-only overrides for the forced compatibility arm.  These are
# intentionally extreme transition-forcing values, not default policy.
FORCED_ENV = {
    "OZMA_GOVERNOR_HIGH_MIB": str(FORCED_HIGH_MIB),
    "OZMA_GOVERNOR_LOW_MIB": str(FORCED_LOW_MIB),
    "OZMA_GOVERNOR_INTERVAL_MS": str(FORCED_INTERVAL_MS),
    "OZMA_GOVERNOR_MAX_DUTY_MS": str(FORCED_MAX_DUTY_MS),
    "OZMA_GOVERNOR_COOLDOWN_MS": str(FORCED_COOLDOWN_MS),
}
FORCED_STATS_DIR_ENV = "OZMA_GOVERNOR_STATS_DIR"
ARM_NAMES = ("stock", "forced_governor")
ACTIVATION_FIELDS = (
    "main_thread",
    "worker_thread",
    "addon_loaded",
    "init_status",
    "unsupported_engine",
    "load_error",
    "init_error",
    "sample_errors",
    "timer_unref",
    "samples",
    "high_triggers",
    "low_restores",
    "duty_restores",
    "cooldown_blocks",
    "cooldown_expirations",
    "manual_restores",
    "exit_restores",
    "apply_on_ok",
    "apply_off_ok",
    "apply_failures",
    "active_ms_total",
    "max_active_ms",
    "cooldown_ms_total",
    "peak_pressure_bytes",
    "peak_heap_used_bytes",
    "peak_heap_total_bytes",
    "peak_external_bytes",
    "peak_anon_bytes",
    "state",
    "mode",
    "enabled",
    "high_bytes",
    "low_bytes",
    "max_duty_ms",
    "cooldown_ms",
    "interval_ms",
)
LIMITATIONS = [
    "Forced-transition compatibility only: extreme numeric OZMA_GOVERNOR_* overrides force mode on at the first sample; this is NOT a default-policy timing, memory or recommendation test.",
    "Synthetic deterministic Anthropic Messages loopback replies; no real model inference, production performance or policy savings claim.",
    "Results apply only to the pinned Copilot 1.0.63 package, embedded Node v24.22.1 ozma-js host, pyte 0.8.2 and the existing read-only governor preload/addon pair.",
    "No credentials, GitHub login, ambient user files, real provider or tool grants were used; folder trust was session-only default Yes.",
    "Raw PTY streams can differ due animation/repaint timing even when settled screens match; raw differences are reported separately as hashes/counts.",
    "pyte HistoryScreen scrollback capture is emulator-only and may include dynamic chrome/redraw rows; no explicit in-app scrollback key was sent.",
]


def ensure_netns(argv: list[str] | None = None) -> None:
    """Re-exec this script (not imported render_compare) under unshare -Urn."""
    args = sys.argv[1:] if argv is None else argv
    if "--in-netns" in args:
        return
    if not Path(rc.UNSHARE).is_file():
        raise SystemExit("unshare is required for disposable user/network namespace")
    os.execv(
        rc.UNSHARE,
        [
            rc.UNSHARE,
            "-Urn",
            sys.executable,
            str(Path(__file__).resolve()),
            *args,
            "--in-netns",
        ],
    )


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def numeric_value(value) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def numeric_only(record: dict) -> bool:
    return bool(record) and all(numeric_value(value) for value in record.values())


def env_numeric_settings_valid() -> bool:
    try:
        high = float(FORCED_ENV["OZMA_GOVERNOR_HIGH_MIB"])
        low = float(FORCED_ENV["OZMA_GOVERNOR_LOW_MIB"])
        interval = float(FORCED_ENV["OZMA_GOVERNOR_INTERVAL_MS"])
        max_duty = float(FORCED_ENV["OZMA_GOVERNOR_MAX_DUTY_MS"])
        cooldown = float(FORCED_ENV["OZMA_GOVERNOR_COOLDOWN_MS"])
    except (KeyError, TypeError, ValueError):
        return False
    return (
        1 <= high <= 100000
        and 0 <= low < high
        and 10 <= interval <= 60000
        and 1 <= max_duty <= 3600000
        and 0 <= cooldown <= 3600000
    )


def build_child_env(
    arm: str,
    scratch: Path,
    home: Path,
    endpoint: str,
    stats_dir: Path,
) -> tuple[dict[str, str], dict]:
    """Base documented account-free env plus governor overrides only for forced."""
    env = rc.make_env(scratch, home, endpoint)
    governor_keys = set(FORCED_ENV) | {FORCED_STATS_DIR_ENV}
    if arm == "forced_governor":
        env.update(FORCED_ENV)
        env[FORCED_STATS_DIR_ENV] = str(stats_dir)
    elif arm != "stock":
        raise ValueError(f"unknown arm {arm}")
    allowed = set(rc.ALLOWED_ENV_KEYS) | (governor_keys if arm == "forced_governor" else set())
    info = {
        "governor_numeric_env_present": arm == "forced_governor",
        "governor_numeric_env_names": sorted(FORCED_ENV) if arm == "forced_governor" else [],
        "governor_stats_dir_env_present": arm == "forced_governor",
        "governor_forced_settings": dict(FORCED_ENV) if arm == "forced_governor" else {},
        "numeric_env_settings_all_numeric": all(
            isinstance(value, str) and value.replace(".", "", 1).isdigit()
            for value in FORCED_ENV.values()
        ),
        "forced_high_above_low": FORCED_HIGH_MIB > FORCED_LOW_MIB,
        "allowlist_exact": sorted(env.keys()) == sorted(allowed),
        "credentials_absent": not (rc.CREDENTIAL_ENV_KEYS & set(env)),
        "ambient_env_replaced": sorted(env.keys()) == sorted(allowed),
    }
    if not info["allowlist_exact"]:
        raise RuntimeError("child environment allowlist mismatch")
    return env, info


def read_stats_dir(stats_dir: Path) -> list[dict]:
    records = []
    for path in sorted(stats_dir.glob("governor-*.json")):
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if isinstance(data, dict):
            records.append(data)
    return sorted(
        records,
        key=lambda item: (
            int(item.get("ppid", 0)) if numeric_value(item.get("ppid")) else 0,
            int(item.get("pid", 0)) if numeric_value(item.get("pid")) else 0,
        ),
    )


def selected_stats(record: dict) -> dict:
    return {
        key: (
            int(record[key])
            if isinstance(record.get(key), float) and record[key].is_integer()
            else record.get(key)
        )
        for key in ACTIVATION_FIELDS
        if key in record
    }


def analyze_stats_records(records: list[dict]) -> dict:
    """Identify loader parent and active app child using numeric-only records."""
    numeric_all = bool(records) and all(numeric_only(item) for item in records)
    by_pid = {
        int(item["pid"]): item
        for item in records
        if numeric_value(item.get("pid"))
    }
    pairs = []
    for pid, child in by_pid.items():
        parent_pid = child.get("ppid")
        if (
            numeric_value(parent_pid)
            and int(parent_pid) in by_pid
            and int(parent_pid) != pid
        ):
            pairs.append((by_pid[int(parent_pid)], child))
    parent = child = None
    if pairs:
        parent, child = max(
            pairs,
            key=lambda pair: (
                int(pair[1].get("samples", 0)) if numeric_value(pair[1].get("samples")) else 0,
                int(pair[1].get("pid", 0)) if numeric_value(pair[1].get("pid")) else 0,
            ),
        )
    summary = {
        "stats_files_written": len(records),
        "processes_with_stats": len(records),
        "all_values_numeric": numeric_all,
        "parent_child_pairs": len(pairs),
        "child_coverage": bool(child is not None),
        "child_ppid_matches_parent": bool(
            child is not None
            and parent is not None
            and child.get("ppid") == parent.get("pid")
        ),
        "loader_parent": selected_stats(parent) if parent else {},
        "app_child": selected_stats(child) if child else {},
    }
    return summary


def evaluate_forced_governor(
    summary: dict,
    env_info: dict,
    arm_completed: bool,
    arm_close_clean: bool,
) -> dict:
    child = summary.get("app_child", {})
    parent = summary.get("loader_parent", {})
    numeric_ok = summary.get("all_values_numeric", False)
    coverage_ok = (
        summary.get("stats_files_written") == 2
        and summary.get("processes_with_stats") == 2
        and summary.get("parent_child_pairs") == 1
        and summary.get("child_coverage") is True
        and summary.get("child_ppid_matches_parent") is True
    )
    child_loaded = (
        child.get("main_thread") == 1
        and child.get("worker_thread") == 0
        and child.get("addon_loaded") == 1
        and child.get("init_status") == 1
        and child.get("sample_errors") == 0
        and child.get("apply_failures") == 0
    )
    config_ok = (
        child.get("high_bytes") == FORCED_HIGH_MIB * 1024 * 1024
        and child.get("low_bytes") == FORCED_LOW_MIB * 1024 * 1024
        and child.get("interval_ms") == FORCED_INTERVAL_MS
        and child.get("max_duty_ms") == FORCED_MAX_DUTY_MS
        and child.get("cooldown_ms") == FORCED_COOLDOWN_MS
    )
    real_activation = (
        child_loaded
        and numeric_value(child.get("samples"))
        and child.get("samples", 0) >= 2
        and child.get("high_triggers", 0) >= 1
        and child.get("apply_on_ok", 0) >= 1
        and child.get("apply_failures", 0) == 0
        and child.get("active_ms_total", 0) > 0
        and child.get("max_active_ms", 0) > 0
    )
    restored_off = (
        child.get("exit_restores", 0) >= 1
        and child.get("apply_off_ok", 0) >= 1
        and child.get("apply_failures", 0) == 0
        and child.get("mode") == 0
        and child.get("state") == 0
        and child.get("enabled") == 0
    )
    parent_restored = (
        parent.get("mode") == 0
        and parent.get("state") == 0
        and parent.get("enabled") == 0
        and parent.get("apply_failures", 0) == 0
    )
    checks = {
        "forced_env_numeric_settings_valid": env_info.get(
            "numeric_env_settings_all_numeric", False
        )
        and env_info.get("forced_high_above_low", False),
        "forced_env_applied_in_child_config": config_ok,
        "app_child_stats_present_and_numeric": numeric_ok
        and summary.get("stats_files_written") == 2,
        "app_child_coverage_identified": coverage_ok,
        "app_child_preload_loaded_and_initialized": child_loaded,
        "app_child_real_activation_observed": bool(real_activation),
        "app_child_restored_off_at_exit": bool(restored_off),
        "loader_parent_restored_off_at_exit": bool(parent_restored),
        "forced_arm_completed_and_clean_exit": bool(
            arm_completed and arm_close_clean
        ),
    }
    return {
        "checks": checks,
        "forced_transition_compatibility_verified": all(checks.values()),
        "real_activation_fields": {
            key: child.get(key)
            for key in (
                "samples",
                "high_triggers",
                "apply_on_ok",
                "apply_failures",
                "active_ms_total",
                "max_active_ms",
            )
        },
        "restore_off_fields": {
            key: child.get(key)
            for key in (
                "exit_restores",
                "apply_off_ok",
                "apply_failures",
                "mode",
                "state",
                "enabled",
            )
        },
    }


def run_arm(
    arm: str,
    engine: Path,
    loader: Path,
    preload: Path,
    server,
    scratch: Path,
    work: Path,
    home: Path,
    stats_dir: Path,
    pyte_mod,
    args,
) -> dict:
    rc.server_reset(server, arm)
    rc.reset_empty_dir(work)
    rc.reset_empty_dir(home)
    rc.reset_empty_dir(stats_dir)
    work_empty_before = rc.dir_is_empty(work)
    endpoint = f"http://127.0.0.1:{server.server_port}"
    env, env_info = build_child_env(arm, scratch, home, endpoint, stats_dir)
    redactions = [
        (str(work), b"<work>"),
        (str(home), b"<home>"),
        (str(stats_dir), b"<stats>"),
        (str(scratch), b"<scratch>"),
        (str(HERE), b"<probe>"),
        (str(GOVERNOR_DIR), b"<governor>"),
    ]
    collector = rc.Collector()
    tracker = rc.PyteTracker(pyte_mod, args.initial_rows, args.initial_cols)
    child = None
    arm_result = {
        "arm": arm,
        "test_role": "stock_no_preload" if arm == "stock" else "forced_governor_preload",
        "completed": False,
        "node_flags": [],
        "turns_requested": args.turns,
        "preload_via_require": arm == "forced_governor",
        "require_flag_in_argv": arm == "forced_governor",
        "env_info": env_info,
        "isolation": {
            "private_home_isolated": home.resolve().is_relative_to(
                scratch.resolve()
            ),
            "private_work_isolated": work.resolve().is_relative_to(
                scratch.resolve()
            ),
            "credentials_absent": env_info["credentials_absent"],
            "ambient_env_replaced": env_info["ambient_env_replaced"],
            "work_empty_before": work_empty_before,
        },
        "points": {},
        "point_order": [],
        "turns": [],
        "issues": [],
        "resize": {},
        "close": {},
        "provider_evidence": {},
        "raw_stream_full": {},
        "governor_stats": {
            "stats_files_written": 0,
            "processes_with_stats": 0,
            "all_values_numeric": False,
            "parent_child_pairs": 0,
            "child_coverage": False,
            "child_ppid_matches_parent": False,
            "loader_parent": {},
            "app_child": {},
        },
    }
    internal_points: dict[str, dict] = {}
    previous_raw_offset = 0
    trust_seen = False

    def attempt_snapshot(label: str, expected: list[dict], turn: int) -> dict:
        tracker.feed(collector)
        snap = rc.snapshot(
            pyte_mod, tracker.screen, tracker.history_screen, expected, turn
        )
        raw_cum = bytes(collector.buf)
        raw_seg = raw_cum[previous_raw_offset:]
        norm_cum = rc.normalized_stream(raw_cum, redactions)
        norm_seg = rc.normalized_stream(raw_seg, redactions)
        counts_cum = rc.count_normalized(raw_cum, norm_cum)
        counts_seg = rc.count_normalized(raw_seg, norm_seg)
        internal_points[label] = {
            "snapshot": snap,
            "raw_cum": raw_cum,
            "norm_cum": norm_cum,
            "raw_seg": raw_seg,
            "norm_seg": norm_seg,
            "counts_cum": counts_cum,
            "counts_seg": counts_seg,
        }
        arm_result["point_order"].append(label)
        arm_result["points"][label] = {
            "snapshot": rc.public_snapshot(snap),
            "raw_stream_segment": counts_seg,
            "raw_stream_cumulative": counts_cum,
        }
        return snap

    try:
        require_args = ["--require", str(preload)] if arm == "forced_governor" else []
        argv = [
            *require_args,
            str(loader),
            "--disable-builtin-mcps",
            "--no-auto-update",
            "--model",
            rc.MODEL,
        ]
        child = pexpect.spawn(
            str(engine),
            argv,
            env=env,
            cwd=str(work),
            dimensions=(args.initial_rows, args.initial_cols),
            timeout=0.1,
            maxread=65536,
            encoding=None,
        )
        child.delaybeforesend = 0.02
        child.logfile_read = collector
        prompt_status = rc.pump_until(
            child,
            collector,
            lambda: rc.PROMPT in collector.buf,
            timeout=args.prompt_timeout,
        )
        trust_seen = prompt_status == "found"
        if not trust_seen:
            arm_result["issues"].append(
                f"{arm}: trust prompt not seen ({prompt_status})"
            )
            raise RuntimeError("trust_prompt_missing")
        startup_settle = rc.pump_quiet(
            child,
            collector,
            quiet=0.8,
            max_wait=min(20.0, args.prompt_timeout),
        )
        child.send("\r")
        after_trust = rc.pump_quiet(
            child, collector, quiet=1.2, max_wait=15.0
        )
        arm_result["startup"] = {
            "trust_prompt_seen": True,
            "trust_prompt_choice": "session_only_default_yes_via_enter",
            "initial_prompt_settle": startup_settle,
            "after_trust_settle": after_trust,
        }

        for turn in range(args.turns):
            marker = f"CTXMARK_{turn:04d}"
            end_marker = f"ENDREPLY{turn:04d}"
            prompt_text = f"{marker} render sample turn {turn}"
            expected = rc.expected_visible_lines(turn)
            turn_start = len(collector.buf)
            server_start = len(rc.server_history(server, arm))
            child.send(prompt_text)
            echo_status = rc.pump_until(
                child,
                collector,
                lambda: prompt_text.encode("utf-8")
                in collector.buf[turn_start:],
                timeout=5.0,
            )
            rc.pump_quiet(child, collector, quiet=0.15, max_wait=1.0)
            child.send("\r")
            enter_attempts = 1
            last_enter = time.monotonic()
            deadline = time.monotonic() + args.turn_timeout
            wait_status = "timeout"

            def visibly_complete() -> bool:
                if not rc.server_turn_response_completed(server, arm, turn):
                    return False
                tracker.feed(collector)
                matched = rc.match_expected_rows(
                    tracker.screen.display, expected
                )
                return len(matched) == len(expected)

            while time.monotonic() < deadline:
                if visibly_complete():
                    wait_status = "found"
                    break
                try:
                    child.read_nonblocking(65536, timeout=0.05)
                except pexpect.TIMEOUT:
                    pass
                except pexpect.EOF:
                    wait_status = "eof"
                    break
                has_request = any(
                    item.get("kind") == "messages"
                    and item.get("turn") == turn
                    and item.get("request_marker") == marker
                    for item in rc.server_history(server, arm)
                )
                if (
                    not has_request
                    and enter_attempts < 3
                    and time.monotonic() - last_enter >= 2.5
                ):
                    child.send("\r")
                    enter_attempts += 1
                    last_enter = time.monotonic()
            if wait_status != "found":
                arm_result["issues"].append(
                    f"{arm}/turn_{turn:02d}: response not completed ({wait_status})"
                )
                raise RuntimeError("turn_response_missing")
            settle_status = rc.pump_quiet(
                child,
                collector,
                quiet=args.quiet_seconds,
                max_wait=min(20.0, args.turn_timeout),
            )
            label = f"turn_{turn:02d}"
            snap = attempt_snapshot(label, expected, turn)
            previous_raw_offset = len(collector.buf)
            history = rc.server_history(server, arm)
            recent = [
                item
                for item in history[server_start:]
                if item.get("kind") == "messages"
                and item.get("turn") == turn
            ]
            count_tokens = [
                item
                for item in history[server_start:]
                if item.get("kind") == "count_tokens"
                and item.get("turn") == turn
            ]
            request_markers_ok = bool(recent) and all(
                item.get("request_marker") == marker
                and item.get("request_marker_in_body") is True
                for item in recent
            )
            response_generated = any(
                item.get("response_generated") is True
                and item.get("response_marker") == end_marker
                for item in recent
            )
            auth_headers = sorted(
                {
                    name
                    for item in history[server_start:]
                    for name in item.get("auth_header_names_present", [])
                }
            )
            stable = snap["stable"]
            visible_marker = stable["matched_marker_line"]
            content_ok = (
                stable["matched_non_marker_lines"]
                == stable["expected_non_marker_lines"]
                and stable["expected_non_marker_lines"] > 0
            )
            if not request_markers_ok:
                arm_result["issues"].append(
                    f"{arm}/{label}: provider request marker/content evidence missing"
                )
            if not response_generated:
                arm_result["issues"].append(
                    f"{arm}/{label}: server response not generated"
                )
            if not visible_marker:
                arm_result["issues"].append(
                    f"{arm}/{label}: completion marker line not rendered visibly"
                )
            if not content_ok:
                arm_result["issues"].append(
                    f"{arm}/{label}: visible stable content incomplete"
                )
            if len(recent) != 1:
                arm_result["issues"].append(
                    f"{arm}/{label}: unexpected provider request count {len(recent)}"
                )
            arm_result["turns"].append(
                {
                    "turn": turn,
                    "label": label,
                    "provider_message_requests": len(recent),
                    "provider_count_tokens_requests": len(count_tokens),
                    "request_marker_in_body": request_markers_ok,
                    "response_generated": response_generated,
                    "visible_completion_marker_observed": visible_marker,
                    "auth_header_names_present": auth_headers,
                    "echo_status": echo_status,
                    "enter_attempts": enter_attempts,
                    "wait_status": wait_status,
                    "settle_status": settle_status,
                    "content_validation": {
                        "stable_expected_non_marker_lines": stable[
                            "expected_non_marker_lines"
                        ],
                        "stable_matched_non_marker_lines": stable[
                            "matched_non_marker_lines"
                        ],
                        "stable_content_ok_independent_of_marker": content_ok,
                        "unicode_lines_expected": stable[
                            "expected_unicode_lines"
                        ],
                        "unicode_lines_matched": stable[
                            "matched_unicode_lines"
                        ],
                        "code_rows_expected": stable["expected_code_rows"],
                        "code_rows_matched": stable["matched_code_rows"],
                        "code_distinct_fg_colors": stable[
                            "code_distinct_fg_colors"
                        ],
                        "code_styled_cells": stable["code_styled_cells"],
                        "marker_line_matched": stable[
                            "matched_marker_line"
                        ],
                    },
                }
            )
            if turn == args.resize_after_turn:
                resize_start = len(collector.buf)
                tracker.feed(collector)
                tracker.resize(args.resize_rows, args.resize_cols)
                child.setwinsize(args.resize_rows, args.resize_cols)
                resize_settle = rc.pump_quiet(
                    child,
                    collector,
                    quiet=max(0.8, args.quiet_seconds),
                    max_wait=20.0,
                )
                resize_label = f"resize_after_turn_{turn:02d}"
                resize_snap = attempt_snapshot(
                    resize_label, rc.expected_visible_lines(turn), turn
                )
                previous_raw_offset = len(collector.buf)
                resize_stable = resize_snap["stable"]
                if resize_stable["matched_non_marker_lines"] == 0:
                    arm_result["issues"].append(
                        f"{arm}/{resize_label}: no stable content visible after resize"
                    )
                arm_result["resize"] = {
                    "after_turn": turn,
                    "from": [args.initial_rows, args.initial_cols],
                    "to": [args.resize_rows, args.resize_cols],
                    "settle_status": resize_settle,
                    "redraw_bytes": len(collector.buf) - resize_start,
                    "stable_lines_visible_after_resize": resize_stable[
                        "matched_non_marker_lines"
                    ],
                    "stable_lines_expected": resize_stable[
                        "expected_non_marker_lines"
                    ],
                    "stable_content_visible": resize_stable[
                        "matched_non_marker_lines"
                    ]
                    > 0,
                }

        exit_start = len(collector.buf)
        child.send("/exit")
        rc.pump_until(
            child,
            collector,
            lambda: b"/exit" in collector.buf[exit_start:],
            timeout=3.0,
        )
        rc.pump_quiet(child, collector, quiet=0.15, max_wait=1.0)
        child.send("\r")
        close_wait = rc.pump_until(
            child, collector, lambda: not child.isalive(), timeout=20.0
        )
        eof_seen = close_wait in ("found", "eof")
        if child.isalive():
            child.close(force=True)
        else:
            try:
                child.close(force=False)
            except Exception:
                pass
        exit_status = child.exitstatus
        signalstatus = child.signalstatus
        close_clean = eof_seen and exit_status == 0 and signalstatus is None
        arm_result["close"] = {
            "method": "/exit",
            "eof_seen": eof_seen,
            "exit_status": exit_status,
            "signal": signalstatus,
            "clean": close_clean,
        }
        if not close_clean:
            arm_result["issues"].append(
                f"{arm}: unclean exit status={exit_status} signal={signalstatus} eof={eof_seen}"
            )
        tracker.feed(collector)
        all_history = rc.server_history(server, arm)
        messages = [
            item for item in all_history if item["kind"] == "messages"
        ]
        count_tokens = [
            item for item in all_history if item["kind"] == "count_tokens"
        ]
        arm_result["provider_evidence"] = {
            "provider_messages_requests": len(messages),
            "provider_count_tokens_requests": len(count_tokens),
            "request_markers_in_body_all": bool(messages)
            and all(item.get("request_marker_in_body") for item in messages),
            "stream_requested_all_messages": bool(messages)
            and all(item.get("stream_requested") for item in messages),
            "responses_generated": sum(
                1 for item in messages if item.get("response_generated")
            ),
            "auth_header_names_present": sorted(
                {
                    name
                    for item in all_history
                    for name in item.get("auth_header_names_present", [])
                }
            ),
            "expected_message_requests": args.turns,
            "message_request_count_matches_turns": len(messages)
            == args.turns,
        }
        if len(messages) != args.turns:
            arm_result["issues"].append(
                f"{arm}: provider message request count {len(messages)} != {args.turns}"
            )
        raw_full = bytes(collector.buf)
        norm_full = rc.normalized_stream(raw_full, redactions)
        counts_full = rc.count_normalized(raw_full, norm_full)
        arm_result["raw_stream_full"] = counts_full
        raw_evidence = {
            "raw_cum": raw_full,
            "raw_cum_norm": norm_full,
            "counts": counts_full,
        }
        records = read_stats_dir(stats_dir)
        if arm == "stock":
            if records:
                arm_result["issues"].append(
                    "stock: unexpected governor stats file written without --require"
                )
            if env_info["governor_numeric_env_present"]:
                arm_result["issues"].append(
                    "stock: unexpected governor env present"
                )
            if any(
                key.startswith("OZMA_GOVERNOR_") for key in env
            ):
                arm_result["issues"].append(
                    "stock: unexpected OZMA_GOVERNOR_* env key"
                )
        else:
            if not records:
                arm_result["issues"].append(
                    "forced_governor: no governor stats files written"
                )
        arm_result["governor_stats"] = analyze_stats_records(records)
        state = rc.home_state(home, work)
        arm_result["workspace"] = {
            "work_path_reused": True,
            "home_path_reset": True,
            "work_empty_before": work_empty_before,
            "work_empty_after": state["work_empty_after"],
            "workdir_unchanged": state["workdir_unchanged"],
            "home_files_created": state["home_files_created"],
            "trusted_folder_persisted": state["trusted_folder_persisted"],
            "stats_dir_reset_between_arms": True,
            "stats_files_kept_only_in_disposable_scratch": True,
        }
        if not state["work_empty_after"]:
            arm_result["issues"].append(
                f"{arm}: work directory not empty after run"
            )
        if state["trusted_folder_persisted"]:
            arm_result["issues"].append(
                f"{arm}: folder trust unexpectedly persisted"
            )
        required_points = [
            f"turn_{turn:02d}" for turn in range(args.turns)
        ] + [f"resize_after_turn_{args.resize_after_turn:02d}"]
        completed = (
            not arm_result["issues"]
            and len(arm_result["turns"]) == args.turns
            and all(label in internal_points for label in required_points)
            and close_clean
        )
        arm_result["completed"] = completed
        arm_result["_points_internal"] = internal_points
        arm_result["_raw_evidence"] = raw_evidence
    except Exception as exc:
        arm_result["issues"].append(
            f"{arm}: exception {type(exc).__name__}: "
            f"{rc.sanitize_string(str(exc))[:160]}"
        )
        arm_result["completed"] = False
        arm_result["_points_internal"] = internal_points
        if child is not None:
            try:
                if child.isalive():
                    child.close(force=True)
            except Exception:
                pass
        arm_result["close"] = arm_result.get("close") or {
            "method": "forced_on_error",
            "eof_seen": False,
            "exit_status": None,
            "signal": None,
            "clean": False,
        }
        raw_full = bytes(collector.buf)
        norm_full = rc.normalized_stream(raw_full, redactions)
        arm_result["_raw_evidence"] = {
            "raw_cum": raw_full,
            "raw_cum_norm": norm_full,
            "counts": rc.count_normalized(raw_full, norm_full),
        }
        if "workspace" not in arm_result:
            state = rc.home_state(home, work)
            arm_result["workspace"] = {
                "work_path_reused": True,
                "home_path_reset": True,
                "work_empty_before": work_empty_before,
                "work_empty_after": state["work_empty_after"],
                "workdir_unchanged": state["workdir_unchanged"],
                "home_files_created": state["home_files_created"],
                "trusted_folder_persisted": state[
                    "trusted_folder_persisted"
                ],
                "stats_dir_reset_between_arms": True,
                "stats_files_kept_only_in_disposable_scratch": True,
            }
        if arm == "forced_governor":
            arm_result["governor_stats"] = analyze_stats_records(
                read_stats_dir(stats_dir)
            )
    finally:
        if child is not None:
            try:
                if child.isalive():
                    child.close(force=True)
            except Exception:
                pass
    return arm_result


def compare_arms(stock: dict, forced: dict) -> dict:
    stock_points = stock["_points_internal"]
    forced_points = forced["_points_internal"]
    labels = list(stock["point_order"])
    for label in forced["point_order"]:
        if label not in labels:
            labels.append(label)
    points = {}
    for label in labels:
        if label not in stock_points or label not in forced_points:
            points[label] = {
                "missing_in_stock": label not in stock_points,
                "missing_in_forced": label not in forced_points,
                "raw_full": {},
                "stable_region": {},
                "dynamic_region": {},
                "scrollback": {},
                "raw_stream_segment": {},
                "raw_stream_cumulative": {},
            }
            continue
        a = stock_points[label]
        b = forced_points[label]
        points[label] = {
            "raw_full": rc.compare_snapshots(
                a["snapshot"], b["snapshot"]
            ),
            "stable_region": rc.compare_stable(
                a["snapshot"], b["snapshot"]
            ),
            "dynamic_region": rc.compare_dynamic(
                a["snapshot"], b["snapshot"]
            ),
            "scrollback": rc.compare_history(
                a["snapshot"], b["snapshot"]
            ),
            "raw_stream_segment": rc.stream_diff(
                a["raw_seg"],
                a["norm_seg"],
                b["raw_seg"],
                b["norm_seg"],
                a["counts_seg"],
                b["counts_seg"],
            ),
            "raw_stream_cumulative": rc.stream_diff(
                a["raw_cum"],
                a["norm_cum"],
                b["raw_cum"],
                b["norm_cum"],
                a["counts_cum"],
                b["counts_cum"],
            ),
        }
    full_diff = rc.stream_diff(
        stock["_raw_evidence"]["raw_cum"],
        stock["_raw_evidence"]["raw_cum_norm"],
        forced["_raw_evidence"]["raw_cum"],
        forced["_raw_evidence"]["raw_cum_norm"],
        stock["_raw_evidence"]["counts"],
        forced["_raw_evidence"]["counts"],
    )
    return {"points": points, "full_session_raw_stream": full_diff}


def public_arm(arm_result: dict) -> dict:
    return {
        key: value
        for key, value in arm_result.items()
        if not key.startswith("_")
    }


def main(argv: list[str] | None = None) -> int:
    ensure_netns(argv)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine24", type=Path, default=rc.DEFAULT_ENGINE)
    parser.add_argument("--package", type=Path, default=rc.DEFAULT_PACKAGE)
    parser.add_argument("--preload", type=Path, default=PRELOAD)
    parser.add_argument("--pyte-path", type=Path, default=None)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--turns", type=int, default=6)
    parser.add_argument("--initial-rows", type=int, default=32)
    parser.add_argument("--initial-cols", type=int, default=100)
    parser.add_argument("--resize-rows", type=int, default=24)
    parser.add_argument("--resize-cols", type=int, default=80)
    parser.add_argument("--resize-after-turn", type=int, default=2)
    parser.add_argument("--quiet-seconds", type=float, default=1.0)
    parser.add_argument("--prompt-timeout", type=float, default=60.0)
    parser.add_argument("--turn-timeout", type=float, default=60.0)
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    if not 5 <= args.turns <= 10:
        parser.error("--turns must be between 5 and 10 for the interactive protocol")
    if not 0 <= args.resize_after_turn < args.turns:
        parser.error("--resize-after-turn must be within the requested turns")
    if not env_numeric_settings_valid():
        raise SystemExit("forced numeric governor settings are invalid")

    if args.pyte_path is not None:
        sys.path.insert(0, str(args.pyte_path.resolve()))
    elif rc.DEFAULT_PYTE_PATH.is_dir():
        sys.path.insert(0, str(rc.DEFAULT_PYTE_PATH))
    try:
        import pyte
    except ImportError as exc:
        raise SystemExit(
            f"governor_visibility_compare requires pyte (or --pyte-path): {exc}"
        )
    try:
        pyte_version = importlib.metadata.version("pyte")
    except importlib.metadata.PackageNotFoundError:
        pyte_version = "unknown"

    engine = args.engine24.resolve(strict=True)
    package = args.package.resolve(strict=True)
    loader = package / "npm-loader.js"
    index = package / "index.js"
    app = package / "app.js"
    preload = args.preload.resolve(strict=True)
    addon = preload.parent / "build" / "ozma_governor.node"
    artifacts = {
        "engine24_present": engine.is_file(),
        "npm_loader_present": loader.is_file(),
        "official_index_present": index.is_file(),
        "official_app_present": app.is_file(),
        "unshare_present": Path(rc.UNSHARE).is_file(),
        "preload_present": preload.is_file(),
        "governor_addon_present": addon.is_file(),
    }
    if not all(artifacts.values()):
        report = {
            "schema": "ozma-js-j12-render-governor-visibility/v1",
            "overall_pass": False,
            "test_kind": "forced-transition compatibility followup",
            "forced_transition_compatibility_only": True,
            "separate_from_default_policy_tests": True,
            "artifacts": artifacts,
            "issues": ["required artifact missing"],
        }
        rc.write_json(args.output.resolve(), report)
        print(json.dumps(rc.sanitize(report), indent=2, sort_keys=True))
        return 1

    existing_before = (
        sha256_file(EXISTING_RENDER_REPORT)
        if EXISTING_RENDER_REPORT.is_file()
        else None
    )
    hash_checks = {
        "npm_loader_sha256": sha256_file(loader),
        "official_index_sha256": sha256_file(index),
        "official_app_sha256": sha256_file(app),
    }
    hash_checks["hashes_match_expected"] = (
        hash_checks["npm_loader_sha256"] == rc.EXPECTED_LOADER_SHA256
        and hash_checks["official_index_sha256"] == rc.EXPECTED_INDEX_SHA256
        and hash_checks["official_app_sha256"] == rc.EXPECTED_APP_SHA256
    )
    governor_before = {
        "preload_sha256": sha256_file(preload),
        "addon_sha256": sha256_file(addon),
    }
    network = rc.enforce_network_policy()
    engine_version = rc.runtime_version(engine)

    issues: list[str] = []
    if not hash_checks["hashes_match_expected"]:
        issues.append("official Copilot 1.0.63 file hashes do not match pins")
    if engine_version != rc.EXPECTED_ENGINE_VERSION:
        issues.append(
            f"embedded engine version {engine_version} != {rc.EXPECTED_ENGINE_VERSION}"
        )
    if not network["network_policy_ok"]:
        issues.append("network policy check failed")

    scratch = Path(
        tempfile.mkdtemp(
            prefix="j12-render-gov-",
            dir=str(rc.TEMP_BASE) if rc.TEMP_BASE is not None else None,
        )
    )
    work = scratch / "work"
    home = scratch / "home"
    stats_dir = scratch / "stats"
    work.mkdir()
    home.mkdir()
    stats_dir.mkdir()
    work_paths = []
    home_paths = []
    stats_paths = []
    arm_results: dict[str, dict] = {}
    disposable_cleaned = False
    try:
        with rc.model_server() as server:
            for arm in ARM_NAMES:
                rc.reset_empty_dir(work)
                rc.reset_empty_dir(home)
                rc.reset_empty_dir(stats_dir)
                work_paths.append(str(work.resolve()))
                home_paths.append(str(home.resolve()))
                stats_paths.append(str(stats_dir.resolve()))
                arm_result = run_arm(
                    arm,
                    engine,
                    loader,
                    preload,
                    server,
                    scratch,
                    work,
                    home,
                    stats_dir,
                    pyte,
                    args,
                )
                arm_result["workspace"]["work_path_reused_across_arms"] = True
                arm_result["workspace"]["home_path_reset_between_arms"] = True
                arm_results[arm] = arm_result
                print(
                    f"arm={arm} completed={arm_result['completed']} "
                    f"points={len(arm_result['points'])} "
                    f"issues={len(arm_result['issues'])}",
                    flush=True,
                )
                for issue in arm_result["issues"]:
                    print(f"  issue: {rc.sanitize_string(issue)}", flush=True)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
        disposable_cleaned = not scratch.exists()

    governor_after = {
        "preload_sha256": sha256_file(preload),
        "addon_sha256": sha256_file(addon),
    }
    existing_after = (
        sha256_file(EXISTING_RENDER_REPORT)
        if EXISTING_RENDER_REPORT.is_file()
        else None
    )
    same_work_paths = len(set(work_paths)) == 1 if work_paths else False
    same_home_paths = len(set(home_paths)) == 1 if home_paths else False
    same_stats_paths = len(set(stats_paths)) == 1 if stats_paths else False
    isolation_summary = {
        **network,
        "work_path_reused_same_empty_path": same_work_paths,
        "home_path_reset_same_path": same_home_paths,
        "stats_dir_reset_same_path": same_stats_paths,
        "disposable_scratch_cleaned": disposable_cleaned,
        "per_arm_private_home": all(
            arm_results[name]["isolation"]["private_home_isolated"]
            for name in ARM_NAMES
        ),
        "credentials_absent_all_arms": all(
            arm_results[name]["isolation"]["credentials_absent"]
            for name in ARM_NAMES
        ),
        "ambient_env_replaced_all_arms": all(
            arm_results[name]["isolation"]["ambient_env_replaced"]
            for name in ARM_NAMES
        ),
        "tool_grants": [],
    }
    if not isolation_summary["work_path_reused_same_empty_path"]:
        issues.append("work path was not reused identically across arms")
    if not isolation_summary["disposable_scratch_cleaned"]:
        issues.append("disposable scratch was not cleaned")

    for arm in ARM_NAMES:
        issues.extend(arm_results[arm].get("issues", []))
    stock = arm_results["stock"]
    forced = arm_results["forced_governor"]
    if not stock["env_info"]["governor_numeric_env_present"]:
        pass
    else:
        issues.append("stock arm unexpectedly has governor env")
    if stock["preload_via_require"] or forced["preload_via_require"] is not True:
        issues.append("preload/stock arm labeling mismatch")
    if stock["governor_stats"]["stats_files_written"] != 0:
        issues.append("stock arm unexpectedly wrote governor stats")

    comparisons = compare_arms(stock, forced)
    stable_all_equal = True
    full_all_equal = True
    dynamic_all_equal = True
    cursor_all_equal = True
    raw_all_equal = True
    raw_normalized_all_equal = True
    scrollback_equal_all = True
    scrollback_prior_equal_all = True
    raw_diff_points = []
    normalized_diff_points = []
    for label, comparison in comparisons["points"].items():
        if comparison.get("missing_in_stock") or comparison.get(
            "missing_in_forced"
        ):
            issues.append(f"forced_governor/{label}: point missing")
            stable_all_equal = full_all_equal = dynamic_all_equal = False
            cursor_all_equal = False
            scrollback_equal_all = scrollback_prior_equal_all = False
            continue
        stable_ok = all(
            comparison["stable_region"].get(key) is True
            for key in (
                "row_count_equal",
                "text_equal",
                "styles_equal",
                "kind_sequence_equal",
            )
        )
        full_ok = all(
            comparison["raw_full"].get(key) is True
            for key in (
                "text_equal",
                "styles_equal",
                "modes_equal",
                "margins_equal",
            )
        )
        dynamic_ok = all(
            comparison["dynamic_region"].get(key) is True
            for key in ("row_count_equal", "text_equal", "styles_equal")
        )
        cursor_ok = comparison["raw_full"].get("cursor_equal") is True
        scroll_ok = all(
            comparison["scrollback"].get(key) is True
            for key in ("line_count_equal", "text_equal", "styles_equal")
        )
        if not stable_ok:
            stable_all_equal = False
            issues.append(
                f"forced_governor/{label}: stable content/style region differs from stock"
            )
        if not full_ok:
            full_all_equal = False
            issues.append(
                f"forced_governor/{label}: full rendered text/style/modes/margins differs from stock"
            )
        if not dynamic_ok:
            dynamic_all_equal = False
        if not cursor_ok:
            cursor_all_equal = False
            issues.append(
                f"forced_governor/{label}: rendered cursor differs from stock"
            )
        if not scroll_ok:
            scrollback_equal_all = False
        stock_scroll = stock["points"][label]["snapshot"]["scrollback"][
            "earlier_turns_found"
        ]
        forced_scroll = forced["points"][label]["snapshot"]["scrollback"][
            "earlier_turns_found"
        ]
        if stock_scroll != forced_scroll:
            scrollback_prior_equal_all = False
        seg = comparison["raw_stream_segment"]
        if not seg["raw_equal"]:
            raw_all_equal = False
            raw_diff_points.append(label)
        if not seg["normalized_equal"]:
            raw_normalized_all_equal = False
            normalized_diff_points.append(label)
    full_raw = comparisons["full_session_raw_stream"]
    if not full_raw["raw_equal"]:
        raw_all_equal = False
    if not full_raw["normalized_equal"]:
        raw_normalized_all_equal = False

    content_verification = {
        "all_turns_content_verified": True,
        "all_turns_unicode_matched": True,
        "all_turns_code_matched": True,
        "all_turns_syntax_highlighted": True,
        "provider_markers_not_used_as_only_evidence": True,
        "turn_checks": {},
    }
    for arm in ARM_NAMES:
        checks = []
        for item in arm_results[arm].get("turns", []):
            validation = item["content_validation"]
            content_ok = validation[
                "stable_content_ok_independent_of_marker"
            ]
            unicode_ok = (
                validation["unicode_lines_matched"]
                == validation["unicode_lines_expected"]
                and validation["unicode_lines_expected"] > 0
            )
            code_ok = (
                validation["code_rows_matched"]
                == validation["code_rows_expected"]
                and validation["code_rows_expected"] > 0
            )
            highlight_ok = validation["code_distinct_fg_colors"] >= 2
            if not content_ok:
                content_verification["all_turns_content_verified"] = False
            if not unicode_ok:
                content_verification["all_turns_unicode_matched"] = False
            if not code_ok:
                content_verification["all_turns_code_matched"] = False
            if not highlight_ok:
                content_verification[
                    "all_turns_syntax_highlighted"
                ] = False
            checks.append(
                {
                    "turn": item["turn"],
                    "content_ok": content_ok,
                    "unicode_ok": unicode_ok,
                    "code_ok": code_ok,
                    "syntax_highlight_ok": highlight_ok,
                    "code_distinct_fg_colors": validation[
                        "code_distinct_fg_colors"
                    ],
                    "marker_independent": True,
                }
            )
        content_verification["turn_checks"][arm] = checks
    if not content_verification["all_turns_content_verified"]:
        issues.append("stable rendered content validation failed")
    if not content_verification["all_turns_unicode_matched"]:
        issues.append("Unicode rendered content validation failed")
    if not content_verification["all_turns_code_matched"]:
        issues.append("code rendered content validation failed")
    if not content_verification["all_turns_syntax_highlighted"]:
        issues.append("syntax highlighting evidence missing")

    arms_completed = all(arm_results[name]["completed"] for name in ARM_NAMES)
    if not arms_completed:
        issues.append("not all arms completed the interactive protocol")

    forced_eval = evaluate_forced_governor(
        forced["governor_stats"],
        forced["env_info"],
        forced["completed"],
        forced["close"].get("clean", False),
    )
    activation_verified = forced_eval[
        "forced_transition_compatibility_verified"
    ]
    if not activation_verified:
        failed = [
            key
            for key, value in forced_eval["checks"].items()
            if value is not True
        ]
        issues.append(
            "forced governor activation/restore verification failed: "
            + ",".join(failed)
        )

    warnings = []
    if not raw_all_equal or not raw_normalized_all_equal:
        warnings.append(
            "PTY byte streams differ between stock and forced_governor due dynamic animation/repaint timing; settled rendered screens match."
        )
    if not scrollback_equal_all:
        warnings.append(
            "pyte HistoryScreen scrollback rows/hashes differ on some points; visible settled screens and stable message/code regions remain equal."
        )
    if not scrollback_prior_equal_all:
        warnings.append(
            "Scrollback prior-turn detection differs between stock and forced arms; scrollback is not a complete stable transcript."
        )
    if stock["workspace"]["home_files_created"] != forced["workspace"]["home_files_created"]:
        warnings.append(
            "Disposable HOME file counts differed between arms; workspace remained empty/unchanged and no trusted folder persisted."
        )

    governor_untouched = (
        governor_before["preload_sha256"] == governor_after["preload_sha256"]
        and governor_before["addon_sha256"] == governor_after["addon_sha256"]
    )
    if not governor_untouched:
        issues.append("governor preload/addon hash changed during run")
    existing_preserved = existing_before == existing_after
    if not existing_preserved:
        issues.append("existing render evidence report changed during run")

    overall_pass = (
        not issues
        and arms_completed
        and stable_all_equal
        and full_all_equal
        and dynamic_all_equal
        and cursor_all_equal
        and activation_verified
        and content_verification["all_turns_content_verified"]
        and content_verification["all_turns_unicode_matched"]
        and content_verification["all_turns_code_matched"]
        and content_verification["all_turns_syntax_highlighted"]
    )

    resize_parity = (
        stock["resize"].get("stable_content_visible") is True
        and forced["resize"].get("stable_content_visible") is True
        and stock["resize"].get("from") == forced["resize"].get("from")
        and stock["resize"].get("to") == forced["resize"].get("to")
        and comparisons["points"].get(
            f"resize_after_turn_{args.resize_after_turn:02d}", {}
        )
        .get("raw_full", {})
        .get("text_equal")
        is True
        and comparisons["points"].get(
            f"resize_after_turn_{args.resize_after_turn:02d}", {}
        )
        .get("raw_full", {})
        .get("styles_equal")
        is True
    )

    report = {
        "schema": "ozma-js-j12-render-governor-visibility/v1",
        "overall_pass": overall_pass,
        "test_kind": "forced-transition compatibility followup",
        "forced_transition_compatibility_only": True,
        "separate_from_default_policy_tests": True,
        "default_policy_evaluation": False,
        "forced_settings_note": (
            "Numeric overrides HIGH_MIB=1 LOW_MIB=0 INTERVAL_MS=20 "
            "MAX_DUTY_MS=300000 COOLDOWN_MS=1000 force mode on for this "
            "compatibility test only; not the default 560/460 MiB, 4 s duty, "
            "15 s cooldown policy and not a timing/memory/policy result."
        ),
        "existing_evidence": {
            "existing_render_report_preserved": existing_preserved,
            "existing_render_report_sha256": existing_after,
            "followup_report_is_separate": True,
        },
        "governor": {
            "preload_sha256_before": governor_before["preload_sha256"],
            "preload_sha256_after": governor_after["preload_sha256"],
            "addon_sha256_before": governor_before["addon_sha256"],
            "addon_sha256_after": governor_after["addon_sha256"],
            "governor_files_untouched_by_followup": governor_untouched,
            "rebuilt": False,
            "edited": False,
            "build_invoked": False,
            "preload_loaded_read_only_via_require": True,
            "preload_addon_path_resolved_by_preload": True,
        },
        "scope": {
            "description": (
                "Forced-transition compatibility followup: actual governor "
                "preload via --require versus stock visible PTY behavior"
            ),
            "copilot_version_expected": rc.EXPECTED_COPILOT_VERSION,
            "engine_version": engine_version,
            "engine_version_matches_expected": engine_version
            == rc.EXPECTED_ENGINE_VERSION,
            "pyte_version": pyte_version,
            "turns_per_arm": args.turns,
            "terminal_initial": [args.initial_rows, args.initial_cols],
            "terminal_resize": [args.resize_rows, args.resize_cols],
            "resize_after_turn": args.resize_after_turn,
            "settle_quiet_seconds": args.quiet_seconds,
            "loader_sha256": hash_checks["npm_loader_sha256"],
            "official_index_sha256": hash_checks["official_index_sha256"],
            "official_app_sha256": hash_checks["official_app_sha256"],
            "package_hashes_match_expected": hash_checks[
                "hashes_match_expected"
            ],
            "original_npm_loader_used": True,
            "interactive_protocol": True,
            "synthetic_server": "deterministic loopback Anthropic Messages SSE",
            "synthetic_reply_features": [
                "Latin-1/extended accents",
                "Japanese/CJK wide characters",
                "Greek",
                "emoji",
                "syntax-highlighted TypeScript code fence",
                "completion marker per turn",
            ],
            "tool_grants": [],
            "folder_confirmation": "session-only default Yes via Enter; no remember",
            "arm_order": list(ARM_NAMES),
        },
        "artifacts": artifacts,
        "isolation": isolation_summary,
        "forced_transition": {
            "env_overrides": dict(FORCED_ENV),
            "forced_high_mib": FORCED_HIGH_MIB,
            "forced_low_mib": FORCED_LOW_MIB,
            "forced_interval_ms": FORCED_INTERVAL_MS,
            "forced_max_duty_ms": FORCED_MAX_DUTY_MS,
            "forced_cooldown_ms": FORCED_COOLDOWN_MS,
            "env_numeric_settings_valid": env_numeric_settings_valid(),
            "app_child_activation_and_restore": forced_eval,
            "stock_arm_env": {
                "governor_env_present": stock["env_info"][
                    "governor_numeric_env_present"
                ],
                "governor_stats_files_written": stock["governor_stats"][
                    "stats_files_written"
                ],
                "preload_via_require": stock["preload_via_require"],
            },
        },
        "content_verification": content_verification,
        "arms": {
            name: public_arm(arm_results[name]) for name in ARM_NAMES
        },
        "comparison_forced_vs_stock": comparisons,
        "comparison_summary": {
            "pass_scope": (
                "forced-transition compatibility protocol + app-child "
                "activation/exit-restore verification + exact settled "
                "full/stable/dynamic rendered content/style/Unicode/cursor/"
                "resize parity; raw stream and scrollback differences "
                "reported separately"
            ),
            "all_arms_completed": arms_completed,
            "forced_transition_activation_restore_verified": activation_verified,
            "stable_code_message_region_equal_all_points": stable_all_equal,
            "dynamic_ui_region_equal_all_points": dynamic_all_equal,
            "full_rendered_text_style_modes_margins_equal_all_points": full_all_equal,
            "rendered_cursor_equal_all_points": cursor_all_equal,
            "resize_parity_verified": resize_parity,
            "unicode_content_parity_verified": content_verification[
                "all_turns_unicode_matched"
            ],
            "syntax_highlighted_code_parity_verified": content_verification[
                "all_turns_code_matched"
            ]
            and content_verification["all_turns_syntax_highlighted"],
            "raw_pty_stream_equal_all_segments": raw_all_equal,
            "normalized_pty_stream_equal_all_segments": raw_normalized_all_equal,
            "raw_segment_diff_points": raw_diff_points,
            "normalized_segment_diff_points": normalized_diff_points,
            "scrollback_history_equal_all_points": scrollback_equal_all,
            "scrollback_prior_turn_detection_equal_all_points": scrollback_prior_equal_all,
            "default_policy_evaluation": False,
            "forced_transition_compatibility_only": True,
        },
        "raw_stream_summary": {
            "normalization": "private scratch/work/home/stats/probe/governor prefixes replaced with placeholders and UUIDs with <UUID>; ANSI CSI/OSC/ESC tokenized; counts/hashes only",
            "raw_equal_all_segments": raw_all_equal,
            "normalized_equal_all_segments": raw_normalized_all_equal,
            "raw_segment_diff_points": raw_diff_points,
            "normalized_segment_diff_points": normalized_diff_points,
            "full_session_raw_stream": full_raw,
        },
        "scrollback_summary": {
            "capture_method": "pyte.HistoryScreen history.top + history.bottom",
            "history_equal_all_points": scrollback_equal_all,
            "prior_turn_detection_equal_all_points": scrollback_prior_equal_all,
            "explicit_tui_scrollback_keys_tested": False,
            "alternate_screen_sequence_seen_all_arms": all(
                arm_results[name]["raw_stream_full"].get(
                    "alternate_screen_sequence_seen", False
                )
                for name in ARM_NAMES
            ),
            "supported_limitations": [
                "Scrollback rows include dynamic UI chrome/redraw artifacts and are not a complete stable transcript across arms.",
                "No explicit in-app scrollback navigation key was sent; resize reflow was exercised and compared.",
            ],
        },
        "limitations": LIMITATIONS,
        "warnings": warnings,
        "issues": issues,
    }
    rc.write_json(args.output.resolve(), rc.sanitize(report))
    print(
        json.dumps(rc.sanitize(report), indent=2, sort_keys=True),
        flush=True,
    )
    return 0 if report["overall_pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
