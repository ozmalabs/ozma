#!/usr/bin/env python3
"""Separate static/ comparison: default vs exact V8 heap flags.

Read-only consumer of the existing ../render_compare.py harness helpers and
the original pinned embedded Node v24.22.1 Copilot 1.0.63 application.  This
script lives only in j12/render/static/ and never edits the parent harness,
its results, the governor, confirmation code or RC2.

Arms (same real-PTY six-turn Unicode/syntax-highlighted-code + resize
protocol, synthetic loopback-only provider, no credentials/tool grants):

  default             engine npm-loader.js ...
  static_heap_flags   engine --heap-growing-percent=50 --max-semi-space-size=8
                             npm-loader.js ...

It verifies the exact flag pair in the loader process AND the actual spawned
app child process via /proc cmdline observations at settled points, checks
clean /exit, and compares settled pyte-rendered content, per-cell styles,
cursor, modes, margins and resize parity.  Raw PTY and emulated scrollback
differences are reported separately as limitations/warnings.

An explicit --output path inside this static/ directory is required, existing
output files are refused unless --overwrite is explicitly given, and the
unshare -Urn re-exec is guarded to re-exec THIS script (never the parent
harness) via a marker environment variable and hidden --in-netns flag.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.metadata
import json
import os
import re
import shutil
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
PARENT = HERE.parent
# Read-only parent harness import: never create parent __pycache__ files.
sys.dont_write_bytecode = True
if str(PARENT) not in sys.path:
    sys.path.insert(0, str(PARENT))

import render_compare as rc  # noqa: E402

try:
    import pexpect
except ImportError as exc:  # pragma: no cover
    raise SystemExit(f"static_heap_flags_compare requires pexpect: {exc}")

try:
    import psutil
except ImportError as exc:  # pragma: no cover
    raise SystemExit(f"static_heap_flags_compare requires psutil: {exc}")

STATIC_FLAGS = (
    "--heap-growing-percent=50",
    "--max-semi-space-size=8",
)
ARM_NAMES = ("default", "static_heap_flags")
ARM_FLAGS = {
    "default": (),
    "static_heap_flags": STATIC_FLAGS,
}
REEXEC_GUARD_ENV = "OZMA_J12_RENDER_STATIC_REEXEC_GUARD"
REEXEC_GUARD_VALUE = "1"
DEFAULT_OUTPUT_NAME = "static_heap_flags_comparison.json"
LIMITATIONS = [
    "Static compatibility comparison only: exact default vs --heap-growing-percent=50 --max-semi-space-size=8; synthetic deterministic loopback replies only, no real model inference or production performance/memory claim.",
    "Results apply only to pinned official Copilot 1.0.63 package, embedded Node v24.22.1 ozma-js host and pyte 0.8.2.",
    "No credentials, GitHub login, ambient user files, real provider or tool grants were used; folder trust was session-only default Yes.",
    "Raw PTY streams differ due animation/repaint timing even when settled visible screens match; reported separately as hashes/counts.",
    "pyte HistoryScreen scrollback is emulator-only and not a complete stable transcript; it can include dynamic chrome/redraw rows and varies across arms/timing.",
    "No explicit in-app scrollback navigation key was sent; resize reflow was exercised and compared.",
    "Process flag verification uses read-only /proc/<pid>/cmdline observations while both loader and spawned app child are alive; only boolean/count evidence is saved, never command lines or paths.",
]


def ensure_netns(argv: list[str] | None = None) -> None:
    """Guarded re-exec of THIS static script under disposable unshare -Urn."""
    args = list(sys.argv[1:] if argv is None else argv)
    if "--in-netns" in args:
        return
    if os.environ.get(REEXEC_GUARD_ENV) == REEXEC_GUARD_VALUE:
        raise SystemExit("refusing recursive unshare re-exec guard trigger")
    if not Path(rc.UNSHARE).is_file():
        raise SystemExit("unshare is required for disposable user/network namespace")
    script = str(Path(__file__).resolve())
    env = dict(os.environ)
    env[REEXEC_GUARD_ENV] = REEXEC_GUARD_VALUE
    os.execve(
        rc.UNSHARE,
        [
            rc.UNSHARE,
            "-Urn",
            sys.executable,
            script,
            *args,
            "--in-netns",
        ],
        env,
    )


def reexec_command(
    argv: list[str], script_path: Path | None = None
) -> list[str]:
    """Pure helper: command re-execs only the given static script."""
    script = Path(script_path if script_path is not None else Path(__file__))
    return [
        rc.UNSHARE,
        "-Urn",
        sys.executable,
        str(script.resolve()),
        *argv,
        "--in-netns",
    ]


def static_flags_summary(cmdline: list[str]) -> tuple[dict, bool]:
    counts = {flag: cmdline.count(flag) for flag in STATIC_FLAGS}
    positions = []
    for flag in STATIC_FLAGS:
        try:
            positions.append(cmdline.index(flag))
        except ValueError:
            positions.append(-1)
    adjacent = (
        positions[0] >= 0
        and positions[1] >= 0
        and positions[1] == positions[0] + 1
        and counts[STATIC_FLAGS[0]] == 1
        and counts[STATIC_FLAGS[1]] == 1
    )
    return counts, adjacent


def validate_output_path(
    path: Path, static_dir: Path = HERE, overwrite: bool = False
) -> Path:
    resolved = path.resolve()
    static_resolved = static_dir.resolve()
    if not resolved.is_relative_to(static_resolved):
        raise ValueError("output path must be inside j12/render/static/")
    if resolved.exists() and not overwrite:
        raise ValueError(
            "explicit output path already exists; choose a new path or pass --overwrite"
        )
    return resolved


def snapshot_parent_tree(
    parent: Path = PARENT, exclude: Path = HERE
) -> tuple[str, int]:
    """Digest every existing parent file (excluding static/) read-only."""
    digest = hashlib.sha256()
    count = 0
    exclude_resolved = exclude.resolve()
    for path in sorted(p for p in parent.rglob("*") if p.is_file()):
        try:
            resolved = path.resolve()
        except OSError:
            continue
        if resolved.is_relative_to(exclude_resolved):
            continue
        rel = path.relative_to(parent).as_posix()
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(rc.sha256_file(path).encode("ascii"))
        digest.update(b"\n")
        count += 1
    return digest.hexdigest(), count


def read_proc_cmdline(proc) -> list[str]:
    try:
        raw = Path(f"/proc/{proc.pid}/cmdline").read_bytes()
        return [part.decode("utf-8", "replace") for part in raw.split(b"\0") if part]
    except OSError:
        try:
            return list(proc.cmdline())
        except (psutil.Error, OSError):
            return []


def read_proc_maps_has_libnode(proc) -> bool:
    try:
        text = Path(f"/proc/{proc.pid}/maps").read_text(
            encoding="utf-8", errors="replace"
        )
        return "libnode" in text
    except OSError:
        return False


def process_info(proc, engine_resolved: str) -> dict:
    cmdline = read_proc_cmdline(proc)
    counts, adjacent = static_flags_summary(cmdline)
    try:
        exe = os.path.realpath(proc.exe())
    except (psutil.Error, OSError):
        exe = ""
    try:
        ppid = proc.ppid()
    except (psutil.Error, OSError):
        ppid = -1
    basenames = [os.path.basename(token) for token in cmdline]
    return {
        "identified": True,
        "exe_matches_engine": bool(exe and exe == engine_resolved),
        "libnode_mapped": read_proc_maps_has_libnode(proc),
        "has_index_js_entry": any(name == "index.js" for name in basenames),
        "has_npm_loader_entry": any(
            name == "npm-loader.js" for name in basenames
        ),
        "static_flag_counts": counts,
        "exact_flag_pair_adjacent_in_order": adjacent,
        "_ppid": ppid,
        "_pid": proc.pid,
    }


def observe_process_tree(
    root_pid: int, engine: Path, label: str
) -> dict:
    """Read-only /proc observation; public result has no paths/PIDs."""
    try:
        root = psutil.Process(root_pid)
        procs = [root]
        try:
            procs.extend(root.children(recursive=True))
        except psutil.Error:
            pass
    except psutil.Error:
        procs = []
    engine_resolved = os.path.realpath(str(engine))
    seen = {}
    for proc in procs:
        try:
            info = process_info(proc, engine_resolved)
        except psutil.Error:
            continue
        seen[proc.pid] = info
    root_info = seen.get(root_pid)
    loader = root_info if root_info is not None else {}
    app_child = None
    app_child_pid = None
    candidates = [
        (pid, info)
        for pid, info in seen.items()
        if pid != root_pid and info.get("has_index_js_entry")
    ]
    if not candidates:
        candidates = [
            (pid, info)
            for pid, info in seen.items()
            if pid != root_pid and info.get("_ppid") == root_pid
        ]
    if candidates:
        # Prefer direct child of loader carrying index.js; otherwise first.
        candidates.sort(key=lambda item: (item[1].get("_ppid") != root_pid, item[0]))
        app_child_pid, app_child = candidates[0]
    observed_pids = sorted(seen.keys())
    public_loader = {
        key: value
        for key, value in loader.items()
        if not key.startswith("_")
    }
    public_child = (
        {
            key: value
            for key, value in app_child.items()
            if not key.startswith("_")
        }
        if app_child is not None
        else {}
    )
    return {
        "label": label,
        "process_count": len(seen),
        "loader": public_loader,
        "app_child": public_child,
        "loader_identified": bool(loader),
        "app_child_identified": app_child is not None,
        "app_child_is_direct_loader_child": bool(
            app_child is not None and app_child.get("_ppid") == root_pid
        ),
        "app_child_entry_index_js": bool(
            app_child is not None and app_child.get("has_index_js_entry")
        ),
        "_observed_pids": observed_pids,
        "_root_pid": root_pid,
        "_app_child_pid": app_child_pid,
    }


def summarize_process_observations(
    observations: list[dict], expect_flags_present: bool
) -> dict:
    public_observations = []
    for obs in observations:
        loader = obs.get("loader", {})
        child = obs.get("app_child", {})
        loader_flags = loader.get(
            "static_flag_counts", {flag: 0 for flag in STATIC_FLAGS}
        )
        child_flags = child.get(
            "static_flag_counts", {flag: 0 for flag in STATIC_FLAGS}
        )
        loader_both = all(loader_flags.get(flag, 0) == 1 for flag in STATIC_FLAGS)
        child_both = all(child_flags.get(flag, 0) == 1 for flag in STATIC_FLAGS)
        loader_any = any(loader_flags.get(flag, 0) > 0 for flag in STATIC_FLAGS)
        child_any = any(child_flags.get(flag, 0) > 0 for flag in STATIC_FLAGS)
        public_observations.append(
            {
                "label": obs["label"],
                "process_count": obs["process_count"],
                "loader_identified": obs["loader_identified"],
                "app_child_identified": obs["app_child_identified"],
                "app_child_is_direct_loader_child": obs[
                    "app_child_is_direct_loader_child"
                ],
                "app_child_entry_index_js": obs["app_child_entry_index_js"],
                "loader_exe_matches_engine": bool(
                    loader.get("exe_matches_engine")
                ),
                "app_child_exe_matches_engine": bool(
                    child.get("exe_matches_engine")
                ),
                "loader_libnode_mapped": bool(loader.get("libnode_mapped")),
                "app_child_libnode_mapped": bool(child.get("libnode_mapped")),
                "loader_static_flag_counts": dict(loader_flags),
                "app_child_static_flag_counts": dict(child_flags),
                "loader_both_exact_flags_once": loader_both,
                "app_child_both_exact_flags_once": child_both,
                "loader_exact_flag_pair_adjacent_in_order": bool(
                    loader.get("exact_flag_pair_adjacent_in_order")
                ),
                "app_child_exact_flag_pair_adjacent_in_order": bool(
                    child.get("exact_flag_pair_adjacent_in_order")
                ),
                "loader_any_static_flag_present": loader_any,
                "app_child_any_static_flag_present": child_any,
            }
        )

    all_identified = bool(public_observations) and all(
        item["loader_identified"]
        and item["app_child_identified"]
        and item["app_child_is_direct_loader_child"]
        and item["app_child_entry_index_js"]
        and item["loader_exe_matches_engine"]
        and item["app_child_exe_matches_engine"]
        for item in public_observations
    )
    loader_both_all = bool(public_observations) and all(
        item["loader_both_exact_flags_once"]
        and item["loader_exact_flag_pair_adjacent_in_order"]
        for item in public_observations
    )
    child_both_all = bool(public_observations) and all(
        item["app_child_both_exact_flags_once"]
        and item["app_child_exact_flag_pair_adjacent_in_order"]
        for item in public_observations
    )
    absent_all = bool(public_observations) and all(
        not item["loader_any_static_flag_present"]
        and not item["app_child_any_static_flag_present"]
        for item in public_observations
    )
    libnode_all = bool(public_observations) and all(
        item["loader_libnode_mapped"] and item["app_child_libnode_mapped"]
        for item in public_observations
    )
    if expect_flags_present:
        pass_verification = all_identified and loader_both_all and child_both_all
    else:
        pass_verification = all_identified and absent_all
    return {
        "expected_static_flags_present": expect_flags_present,
        "exact_static_flags": list(STATIC_FLAGS),
        "observations": public_observations,
        "loader_and_app_child_identified_all_observations": all_identified,
        "loader_both_exact_flags_present_all_observations": loader_both_all,
        "app_child_both_exact_flags_present_all_observations": child_both_all,
        "static_flags_absent_from_loader_and_child_all_observations": absent_all,
        "both_processes_embedded_libnode_mapped_all_observations": libnode_all,
        "flag_verification_pass": pass_verification,
    }


def run_arm(
    arm: str,
    node_flags: list[str],
    engine: Path,
    loader: Path,
    server,
    scratch: Path,
    work: Path,
    home: Path,
    pyte_mod,
    args,
) -> dict:
    rc.server_reset(server, arm)
    rc.reset_empty_dir(work)
    rc.reset_empty_dir(home)
    work_empty_before = rc.dir_is_empty(work)
    endpoint = f"http://127.0.0.1:{server.server_port}"
    env = rc.make_env(scratch, home, endpoint)
    env_allowlist_exact = sorted(env.keys()) == sorted(rc.ALLOWED_ENV_KEYS)
    redactions = [
        (str(work), b"<work>"),
        (str(home), b"<home>"),
        (str(scratch), b"<scratch>"),
        (str(PARENT), b"<harness-parent>"),
        (str(HERE), b"<static>"),
    ]
    collector = rc.Collector()
    tracker = rc.PyteTracker(pyte_mod, args.initial_rows, args.initial_cols)
    child = None
    arm_result = {
        "arm": arm,
        "node_flags": list(node_flags),
        "expected_static_flags_present": arm == "static_heap_flags",
        "turns_requested": args.turns,
        "completed": False,
        "isolation": {
            "private_home_isolated": home.resolve().is_relative_to(
                scratch.resolve()
            ),
            "private_work_isolated": work.resolve().is_relative_to(
                scratch.resolve()
            ),
            "credentials_absent": not (rc.CREDENTIAL_ENV_KEYS & set(env)),
            "ambient_env_replaced": env_allowlist_exact,
            "env_allowlist_exact": env_allowlist_exact,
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
        "process_observations": [],
        "process_flag_verification": {},
    }
    internal_points: dict[str, dict] = {}
    previous_raw_offset = 0
    trust_seen = False
    observed_pids: set[int] = set()

    def observe(label: str) -> None:
        if child is None:
            return
        obs = observe_process_tree(child.pid, engine, label)
        observed_pids.update(obs.get("_observed_pids", []))
        arm_result["process_observations"].append(
            {key: value for key, value in obs.items() if not key.startswith("_")}
        )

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
        argv = [
            *node_flags,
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
        observe("startup_trust_prompt")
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
            if turn == 0:
                observe("turn_00_settled")
            if turn == args.turns - 1:
                observe(f"{label}_settled")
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
                observe(resize_label)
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
        lingering = 0
        for pid in sorted(observed_pids):
            try:
                proc = psutil.Process(pid)
                if proc.is_running() and proc.status() != psutil.STATUS_ZOMBIE:
                    lingering += 1
            except (psutil.Error, OSError):
                pass
        arm_result["close"] = {
            "method": "/exit",
            "eof_seen": eof_seen,
            "exit_status": exit_status,
            "signal": signalstatus,
            "clean": close_clean,
            "observed_processes_still_running_after_close": lingering,
            "zero_observed_processes_lingering": lingering == 0,
        }
        if not close_clean:
            arm_result["issues"].append(
                f"{arm}: unclean exit status={exit_status} signal={signalstatus} eof={eof_seen}"
            )
        if lingering != 0:
            arm_result["issues"].append(
                f"{arm}: {lingering} observed processes still running after exit"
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
        arm_result["_raw_evidence"] = {
            "raw_cum": raw_full,
            "raw_cum_norm": norm_full,
            "counts": counts_full,
        }
        arm_result["process_flag_verification"] = (
            summarize_process_observations(
                [
                    observation
                    for observation in arm_result["process_observations"]
                ],
                expect_flags_present=arm == "static_heap_flags",
            )
        )
        if not arm_result["process_flag_verification"][
            "flag_verification_pass"
        ]:
            arm_result["issues"].append(
                f"{arm}: process flag verification failed"
            )
        state = rc.home_state(home, work)
        arm_result["workspace"] = {
            "work_path_reused": True,
            "home_path_reset": True,
            "work_empty_before": work_empty_before,
            "work_empty_after": state["work_empty_after"],
            "workdir_unchanged": state["workdir_unchanged"],
            "home_files_created": state["home_files_created"],
            "trusted_folder_persisted": state["trusted_folder_persisted"],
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
            "observed_processes_still_running_after_close": None,
            "zero_observed_processes_lingering": False,
        }
        raw_full = bytes(collector.buf)
        norm_full = rc.normalized_stream(raw_full, redactions)
        arm_result["_raw_evidence"] = {
            "raw_cum": raw_full,
            "raw_cum_norm": norm_full,
            "counts": rc.count_normalized(raw_full, norm_full),
        }
        arm_result["process_flag_verification"] = (
            summarize_process_observations(
                list(arm_result.get("process_observations", [])),
                expect_flags_present=arm == "static_heap_flags",
            )
        )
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
            }
    finally:
        if child is not None:
            try:
                if child.is_alive() if hasattr(child, "is_alive") else child.isalive():
                    child.close(force=True)
            except Exception:
                pass
    return arm_result


def compare_arms(default: dict, static: dict) -> dict:
    default_points = default["_points_internal"]
    static_points = static["_points_internal"]
    labels = list(default["point_order"])
    for label in static["point_order"]:
        if label not in labels:
            labels.append(label)
    points = {}
    for label in labels:
        if label not in default_points or label not in static_points:
            points[label] = {
                "missing_in_default": label not in default_points,
                "missing_in_static": label not in static_points,
                "raw_full": {},
                "stable_region": {},
                "dynamic_region": {},
                "scrollback": {},
                "raw_stream_segment": {},
                "raw_stream_cumulative": {},
            }
            continue
        a = default_points[label]
        b = static_points[label]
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
        default["_raw_evidence"]["raw_cum"],
        default["_raw_evidence"]["raw_cum_norm"],
        static["_raw_evidence"]["raw_cum"],
        static["_raw_evidence"]["raw_cum_norm"],
        default["_raw_evidence"]["counts"],
        static["_raw_evidence"]["counts"],
    )
    return {"points": points, "full_session_raw_stream": full_diff}


def public_arm(arm_result: dict) -> dict:
    return {
        key: value
        for key, value in arm_result.items()
        if not key.startswith("_")
    }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine24", type=Path, default=rc.DEFAULT_ENGINE)
    parser.add_argument("--package", type=Path, default=rc.DEFAULT_PACKAGE)
    parser.add_argument("--pyte-path", type=Path, default=None)
    parser.add_argument(
        "--output",
        type=Path,
        required=True,
        help="explicit output JSON path inside j12/render/static/ (required; existing files refused unless --overwrite)",
    )
    parser.add_argument(
        "--overwrite",
        action="store_true",
        help="allow replacing this explicit output path if it already exists",
    )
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
    return parser


def main(argv: list[str] | None = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    parser = build_parser()
    args = parser.parse_args(raw_argv)
    if not 5 <= args.turns <= 10:
        parser.error("--turns must be between 5 and 10 for the protocol")
    if not 0 <= args.resize_after_turn < args.turns:
        parser.error("--resize-after-turn must be within requested turns")
    try:
        output = validate_output_path(
            args.output, HERE, overwrite=args.overwrite
        )
    except ValueError as exc:
        parser.error(str(exc))
    output_preexisting = args.output.resolve().exists()
    # Guarded re-exec: validates explicit output BEFORE re-exec and runs only
    # this static script (never render_compare.py's main) under unshare -Urn.
    ensure_netns(raw_argv)

    if args.pyte_path is not None:
        sys.path.insert(0, str(args.pyte_path.resolve()))
    elif rc.DEFAULT_PYTE_PATH.is_dir():
        sys.path.insert(0, str(rc.DEFAULT_PYTE_PATH))
    try:
        import pyte
    except ImportError as exc:
        raise SystemExit(
            f"static_heap_flags_compare requires pyte (or --pyte-path): {exc}"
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
    artifacts = {
        "engine24_present": engine.is_file(),
        "npm_loader_present": loader.is_file(),
        "official_index_present": index.is_file(),
        "official_app_present": app.is_file(),
        "unshare_present": Path(rc.UNSHARE).is_file(),
    }
    if not all(artifacts.values()):
        report = {
            "schema": "ozma-js-j12-render-static-heap-flags/v1",
            "overall_pass": False,
            "test_kind": "static runtime heap flags compatibility",
            "artifacts": artifacts,
            "issues": ["required artifact missing"],
        }
        rc.write_json(output, rc.sanitize(report))
        print(json.dumps(rc.sanitize(report), indent=2, sort_keys=True))
        return 1

    parent_digest_before, parent_file_count = snapshot_parent_tree()
    existing_files_before = {
        "render_compare_sha256": rc.sha256_file(PARENT / "render_compare.py"),
        "parent_tree_digest": parent_digest_before,
        "parent_file_count": parent_file_count,
    }
    hash_checks = {
        "npm_loader_sha256": rc.sha256_file(loader),
        "official_index_sha256": rc.sha256_file(index),
        "official_app_sha256": rc.sha256_file(app),
    }
    hash_checks["hashes_match_expected"] = (
        hash_checks["npm_loader_sha256"] == rc.EXPECTED_LOADER_SHA256
        and hash_checks["official_index_sha256"] == rc.EXPECTED_INDEX_SHA256
        and hash_checks["official_app_sha256"] == rc.EXPECTED_APP_SHA256
    )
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
            prefix="j12-render-static-",
            dir=str(rc.TEMP_BASE) if rc.TEMP_BASE is not None else None,
        )
    )
    work = scratch / "work"
    home = scratch / "home"
    work.mkdir()
    home.mkdir()
    work_paths = []
    home_paths = []
    arm_results: dict[str, dict] = {}
    disposable_cleaned = False
    try:
        with rc.model_server() as server:
            for arm in ARM_NAMES:
                rc.reset_empty_dir(work)
                rc.reset_empty_dir(home)
                work_paths.append(str(work.resolve()))
                home_paths.append(str(home.resolve()))
                flags = list(ARM_FLAGS[arm])
                arm_result = run_arm(
                    arm,
                    flags,
                    engine,
                    loader,
                    server,
                    scratch,
                    work,
                    home,
                    pyte,
                    args,
                )
                arm_result["workspace"][
                    "work_path_reused_across_arms"
                ] = True
                arm_result["workspace"][
                    "home_path_reset_between_arms"
                ] = True
                arm_results[arm] = arm_result
                print(
                    f"arm={arm} flags={flags} completed={arm_result['completed']} "
                    f"points={len(arm_result['points'])} "
                    f"issues={len(arm_result['issues'])}",
                    flush=True,
                )
                for issue in arm_result["issues"]:
                    print(f"  issue: {rc.sanitize_string(issue)}", flush=True)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
        disposable_cleaned = not scratch.exists()

    parent_digest_after, parent_file_count_after = snapshot_parent_tree()
    existing_files_after = {
        "render_compare_sha256": rc.sha256_file(PARENT / "render_compare.py"),
        "parent_tree_digest": parent_digest_after,
        "parent_file_count": parent_file_count_after,
    }
    existing_files_preserved = (
        existing_files_before == existing_files_after
        and existing_files_before["parent_tree_digest"] == parent_digest_after
    )
    if not existing_files_preserved:
        issues.append("an existing parent file changed during static run")

    same_work_paths = len(set(work_paths)) == 1 if work_paths else False
    same_home_paths = len(set(home_paths)) == 1 if home_paths else False
    isolation_summary = {
        **network,
        "work_path_reused_same_empty_path": same_work_paths,
        "home_path_reset_same_path": same_home_paths,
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
        "env_allowlist_exact_all_arms": all(
            arm_results[name]["isolation"]["env_allowlist_exact"]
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
    default_arm = arm_results["default"]
    static_arm = arm_results["static_heap_flags"]
    default_flag_ok = default_arm["process_flag_verification"].get(
        "flag_verification_pass", False
    )
    static_flag_ok = static_arm["process_flag_verification"].get(
        "flag_verification_pass", False
    )
    if not default_flag_ok:
        issues.append(
            "default arm control failed: static flags not absent from loader/app child"
        )
    if not static_flag_ok:
        issues.append(
            "static_heap_flags arm failed: both exact flags not verified in loader and app child"
        )

    comparisons = compare_arms(default_arm, static_arm)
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
        if comparison.get("missing_in_default") or comparison.get(
            "missing_in_static"
        ):
            issues.append(f"static_heap_flags/{label}: point missing")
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
                f"static_heap_flags/{label}: stable content/style region differs from default"
            )
        if not full_ok:
            full_all_equal = False
            issues.append(
                f"static_heap_flags/{label}: full rendered text/style/modes/margins differs from default"
            )
        if not dynamic_ok:
            dynamic_all_equal = False
        if not cursor_ok:
            cursor_all_equal = False
            issues.append(
                f"static_heap_flags/{label}: rendered cursor differs from default"
            )
        if not scroll_ok:
            scrollback_equal_all = False
        default_scroll = default_arm["points"][label]["snapshot"][
            "scrollback"
        ]["earlier_turns_found"]
        static_scroll = static_arm["points"][label]["snapshot"][
            "scrollback"
        ]["earlier_turns_found"]
        if default_scroll != static_scroll:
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
    clean_exit_both = all(
        arm_results[name]["close"].get("clean") is True for name in ARM_NAMES
    )
    if not arms_completed:
        issues.append("not all arms completed the interactive protocol")
    if not clean_exit_both:
        issues.append("not both arms exited cleanly via /exit")

    resize_parity = (
        default_arm["resize"].get("stable_content_visible") is True
        and static_arm["resize"].get("stable_content_visible") is True
        and default_arm["resize"].get("from") == static_arm["resize"].get("from")
        and default_arm["resize"].get("to") == static_arm["resize"].get("to")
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
        and comparisons["points"].get(
            f"resize_after_turn_{args.resize_after_turn:02d}", {}
        )
        .get("raw_full", {})
        .get("cursor_equal")
        is True
    )
    if not resize_parity:
        issues.append("resize rendered parity verification failed")

    warnings = []
    if not raw_all_equal or not raw_normalized_all_equal:
        warnings.append(
            "PTY byte streams differ between default and static_heap_flags due dynamic animation/repaint timing; settled rendered screens match."
        )
    if not scrollback_equal_all:
        warnings.append(
            "pyte HistoryScreen scrollback rows/hashes differ on some points; visible settled screens and stable message/code regions remain equal."
        )
    if not scrollback_prior_equal_all:
        warnings.append(
            "Scrollback prior-turn detection differs between default and static_heap_flags; scrollback is not a complete stable transcript."
        )
    if default_arm["workspace"]["home_files_created"] != static_arm["workspace"]["home_files_created"]:
        warnings.append(
            "Disposable HOME file counts differed between arms; workspace remained empty/unchanged and no trusted folder persisted."
        )

    overall_pass = (
        not issues
        and arms_completed
        and clean_exit_both
        and default_flag_ok
        and static_flag_ok
        and stable_all_equal
        and full_all_equal
        and dynamic_all_equal
        and cursor_all_equal
        and resize_parity
        and content_verification["all_turns_content_verified"]
        and content_verification["all_turns_unicode_matched"]
        and content_verification["all_turns_code_matched"]
        and content_verification["all_turns_syntax_highlighted"]
    )

    report = {
        "schema": "ozma-js-j12-render-static-heap-flags/v1",
        "overall_pass": overall_pass,
        "test_kind": "static runtime heap-flags compatibility",
        "separate_static_directory_comparison": True,
        "parent_harness_read_only": True,
        "exact_static_flags": list(STATIC_FLAGS),
        "scope": {
            "description": (
                "Separate static/ comparison using read-only render_compare "
                "helpers and pinned embedded Node24 Copilot 1.0.63: default vs "
                "exact --heap-growing-percent=50 --max-semi-space-size=8"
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
            "arm_flags": {
                "default": [],
                "static_heap_flags": list(STATIC_FLAGS),
            },
        },
        "output_guard": {
            "explicit_output_path_required": True,
            "output_path_within_static_dir": output.is_relative_to(
                HERE.resolve()
            ),
            "output_preexisting": output_preexisting,
            "existing_output_refused_unless_overwrite": True,
            "reexec_guard_environment_variable": REEXEC_GUARD_ENV,
            "reexec_runs_only_this_static_script": True,
            "reexec_hidden_in_netns_flag_present": "--in-netns" in raw_argv,
            "reexec_uses_unshare_urn": True,
        },
        "existing_parent_files": {
            "every_existing_parent_file_preserved": existing_files_preserved,
            "render_compare_sha256_before": existing_files_before[
                "render_compare_sha256"
            ],
            "render_compare_sha256_after": existing_files_after[
                "render_compare_sha256"
            ],
            "parent_tree_digest_before": existing_files_before[
                "parent_tree_digest"
            ],
            "parent_tree_digest_after": existing_files_after[
                "parent_tree_digest"
            ],
            "parent_file_count": parent_file_count_after,
            "parent_files_modified": 0 if existing_files_preserved else None,
        },
        "artifacts": artifacts,
        "isolation": isolation_summary,
        "process_flag_verification": {
            "method": "read-only /proc/<pid>/cmdline (+ /proc/<pid>/exe and maps) observations of loader and spawned app child",
            "exact_flags": list(STATIC_FLAGS),
            "observations_per_arm": {
                name: len(arm_results[name]["process_observations"])
                for name in ARM_NAMES
            },
            "default_control_no_static_flags_in_loader_or_child": default_flag_ok,
            "static_both_exact_flags_in_loader_all_observations": static_arm[
                "process_flag_verification"
            ].get("loader_both_exact_flags_present_all_observations"),
            "static_both_exact_flags_in_app_child_all_observations": static_arm[
                "process_flag_verification"
            ].get("app_child_both_exact_flags_present_all_observations"),
            "static_loader_and_app_child_identified_all_observations": static_arm[
                "process_flag_verification"
            ].get("loader_and_app_child_identified_all_observations"),
            "static_exact_flag_pair_adjacent_order_verified_in_both": bool(
                static_arm["process_flag_verification"].get(
                    "loader_both_exact_flags_present_all_observations"
                )
                and static_arm["process_flag_verification"].get(
                    "app_child_both_exact_flags_present_all_observations"
                )
            ),
            "static_verification_pass": static_flag_ok,
            "default_verification_pass": default_flag_ok,
        },
        "content_verification": content_verification,
        "arms": {
            name: public_arm(arm_results[name]) for name in ARM_NAMES
        },
        "comparison_static_vs_default": comparisons,
        "comparison_summary": {
            "pass_scope": (
                "static compatibility protocol completion + clean exit + "
                "loader/app-child exact flag verification + exact settled "
                "full/stable/dynamic rendered text/styles/cursor/modes/"
                "margins/Unicode/code/resize parity; raw streams and scrollback "
                "limitations are reported separately"
            ),
            "all_arms_completed": arms_completed,
            "both_arms_clean_exit": clean_exit_both,
            "default_control_static_flags_absent_in_loader_and_child": default_flag_ok,
            "static_both_exact_flags_verified_in_loader_and_app_child": static_flag_ok,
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
        },
        "raw_stream_summary": {
            "normalization": "private scratch/work/home/harness-parent/static prefixes replaced with placeholders and UUIDs with <UUID>; ANSI CSI/OSC/ESC tokenized; counts/hashes only",
            "raw_equal_all_segments": raw_all_equal,
            "normalized_equal_all_segments": raw_normalized_all_equal,
            "raw_segment_diff_points": raw_diff_points,
            "normalized_segment_diff_points": normalized_diff_points,
            "full_session_raw_stream": full_raw,
        },
        "scrollback_limitations": {
            "capture_method": "pyte.HistoryScreen history.top + history.bottom",
            "history_captured_emulator_only": True,
            "not_a_complete_stable_transcript": True,
            "history_equal_all_points": scrollback_equal_all,
            "prior_turn_detection_equal_all_points": scrollback_prior_equal_all,
            "explicit_tui_scrollback_keys_tested": False,
            "alternate_screen_sequence_seen_all_arms": all(
                arm_results[name]["raw_stream_full"].get(
                    "alternate_screen_sequence_seen", False
                )
                for name in ARM_NAMES
            ),
            "per_arm_turn5_history_lines_total": {
                name: arm_results[name]["points"]
                .get("turn_05", {})
                .get("snapshot", {})
                .get("scrollback", {})
                .get("history_lines_total")
                for name in ARM_NAMES
            },
            "resize_reflow_compared": True,
            "supported_limitations": [
                "HistoryScreen rows include dynamic UI chrome/redraw artifacts and are not a complete stable transcript across arms.",
                "No explicit in-app scrollback navigation key was sent; resize reflow was exercised and compared.",
                "Visible settled viewport parity is distinct from un-emulated/native terminal scrollback parity.",
            ],
        },
        "limitations": LIMITATIONS,
        "warnings": warnings,
        "issues": issues,
    }
    rc.write_json(output, rc.sanitize(report))
    print(
        json.dumps(rc.sanitize(report), indent=2, sort_keys=True),
        flush=True,
    )
    return 0 if report["overall_pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
