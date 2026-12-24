#!/usr/bin/env python3
"""Run matched 100-turn default vs adaptive-governor PTY arms read-only.

The existing session/newer/pty_engine24.py is invoked unchanged with
--arm loader_default. The adaptive arm uses a tiny generated exec wrapper that
passes `--require .../preload.cjs` and a numeric-stats directory to the real
ozma-js binary. Both arms use the original npm-loader.js and the same
100-turn, 1000-line, 1,000,000-token-loopback settings.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
PTY_ENGINE24 = HERE.parent.parent / "session" / "newer" / "pty_engine24.py"
DEFAULT_ENGINE = Path(
    "/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js"
)
DEFAULT_OUTPUT = HERE / "results"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    tmp.replace(path)


def make_wrapper(path: Path, engine: Path, preload: Path, stats_dir: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    # pty_engine24's child env is fixed, so the wrapper supplies the opt-in
    # --require and statistics directory itself.
    text = f"""#!/bin/sh
set -eu
REAL='{engine}'
PRELOAD='{preload}'
case "${{1:-}}" in
  */npm-loader.js)
    export OZMA_GOVERNOR_STATS_DIR='{stats_dir}'
    mkdir -p "$OZMA_GOVERNOR_STATS_DIR"
    exec "$REAL" --require "$PRELOAD" "$@"
    ;;
  *)
    exec "$REAL" "$@"
    ;;
esac
"""
    path.write_text(text, encoding="utf-8")
    path.chmod(0o755)


def run_arm(engine: Path, output: Path, turns: int, arm_limit: float) -> dict:
    cmd = [
        sys.executable,
        str(PTY_ENGINE24),
        "--arm",
        "loader_default",
        "--turns",
        str(turns),
        "--lines",
        "1000",
        "--engine24",
        str(engine),
        "--output",
        str(output),
        "--arm-limit",
        str(arm_limit),
    ]
    result = subprocess.run(cmd)
    report = json.loads(output.read_text(encoding="utf-8"))
    report["_pty_engine24_exit_code"] = result.returncode
    return report


def validate_numeric_stats(stats: dict) -> bool:
    return all(
        isinstance(value, (int, float)) and not isinstance(value, bool)
        for value in stats.values()
    )


def read_stats(stats_dir: Path) -> list[dict]:
    records = []
    for path in sorted(stats_dir.glob("governor-*.json")):
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if isinstance(data, dict):
            records.append(data)
    return sorted(records, key=lambda item: (item.get("ppid", 0), item.get("pid", 0)))


def child_coverage(records: list[dict]) -> dict:
    by_pid = {
        int(item["pid"]): item for item in records if isinstance(item.get("pid"), int)
    }
    pairs = []
    for pid, child in by_pid.items():
        parent_pid = child.get("ppid")
        if isinstance(parent_pid, int) and parent_pid in by_pid and parent_pid != pid:
            pairs.append((by_pid[parent_pid], child))
    child = None
    parent = None
    if pairs:
        parent, child = max(
            pairs,
            key=lambda pair: (pair[1].get("samples", 0), pair[1].get("pid", 0)),
        )
    return {
        "processes_with_stats": len(records),
        "parent_child_pairs": len(pairs),
        "child_coverage": 1 if child is not None else 0,
        "child_ppid_matches_parent": (
            1
            if child is not None and child.get("ppid") == parent.get("pid")
            else 0
        ),
        "child_addon_loaded": child.get("addon_loaded", 0) if child else 0,
        "child_samples": child.get("samples", 0) if child else 0,
        "child_high_triggers": child.get("high_triggers", 0) if child else 0,
        "child_low_restores": child.get("low_restores", 0) if child else 0,
        "child_duty_restores": child.get("duty_restores", 0) if child else 0,
        "child_exit_restores": child.get("exit_restores", 0) if child else 0,
        "child_mode_at_exit": child.get("mode", 0) if child else 0,
        "child_enabled_at_exit": child.get("enabled", 0) if child else 0,
        "parent_high_triggers": parent.get("high_triggers", 0) if parent else 0,
        "parent_samples": parent.get("samples", 0) if parent else 0,
        "all_values_numeric": 1
        if records and all(validate_numeric_stats(item) for item in records)
        else 0,
    }


def arm_compact(report: dict) -> dict:
    return {
        "completed": bool(report.get("completed")),
        "timed_out": bool(report.get("timed_out")),
        "failure": report.get("failure"),
        "turns_requested": report.get("turns_requested"),
        "turns_completed": report.get("turns_completed"),
        "lines_per_response": report.get("lines_per_response"),
        "max_prompt_tokens_env": report.get("max_prompt_tokens_env"),
        "elapsed_s": report.get("elapsed_s"),
        "peak_pss_kib": report.get("peak_pss_kib"),
        "peak_rss_kib": report.get("peak_rss_kib"),
        "last_turn_pss_kib": report.get("last_turn_pss_kib"),
        "baseline_memory": report.get("baseline_memory"),
        "close": report.get("close"),
        "observed_output_markers": report.get("observed_output_markers"),
        "missing_markers": report.get("missing_markers"),
        "counts_distinct": report.get("counts_distinct"),
        "compaction": {
            key: report.get("compaction", {}).get(key)
            for key in (
                "observed",
                "events",
                "event_counts",
                "request_bytes_drop_events",
                "first_request_bytes",
                "last_request_bytes",
            )
        },
        "request_response_evidence": report.get("request_response_evidence"),
        "workspace": report.get("workspace"),
        "completion_checks": report.get("completion_checks"),
        "partial_preserved": report.get("partial_preserved"),
        "pty_engine24_exit_code": report.get("_pty_engine24_exit_code"),
    }


def markers_and_accounting(default: dict, adaptive: dict) -> dict:
    def marker_seq(report: dict) -> list[tuple]:
        return [
            (row[0], row[1], row[6], row[9], row[10])
            for row in report.get("rows", [])
        ]

    def request_seq(report: dict) -> list[tuple]:
        return [
            (row[0], row[3], row[4], row[5], row[7], row[8])
            for row in report.get("rows", [])
        ]

    return {
        "visible_marker_rows_equal": 1
        if marker_seq(default) == marker_seq(adaptive)
        else 0,
        "request_response_rows_equal": 1
        if request_seq(default) == request_seq(adaptive)
        else 0,
        "compaction_observed_equal": 1
        if default.get("compaction") == adaptive.get("compaction")
        else 0,
        "both_clean_exit": 1
        if default.get("close", {}).get("clean")
        and adaptive.get("close", {}).get("clean")
        else 0,
        "both_completed": 1
        if default.get("completed") and adaptive.get("completed")
        else 0,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", type=Path, default=DEFAULT_ENGINE)
    parser.add_argument("--output-dir", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--turns", type=int, default=100)
    parser.add_argument("--arm-limit", type=float, default=720.0)
    parser.add_argument(
        "--order",
        default="default,adaptive",
        choices=("default,adaptive", "adaptive,default"),
    )
    args = parser.parse_args()
    engine = args.engine.resolve(strict=True)
    if not PTY_ENGINE24.is_file():
        raise SystemExit(f"missing read-only pty_engine24.py: {PTY_ENGINE24}")
    output_dir = args.output_dir.resolve()
    output_dir.mkdir(parents=True, exist_ok=True)
    stats_dir = output_dir / "adaptive_runtime"
    if stats_dir.exists():
        shutil.rmtree(stats_dir)
    stats_dir.mkdir(parents=True)
    wrapper = output_dir / "wrappers" / "engine_governor.sh"
    preload = HERE / "preload.cjs"
    make_wrapper(wrapper, engine, preload, stats_dir)

    default_path = output_dir / "governor_default.json"
    adaptive_path = output_dir / "governor_adaptive.json"
    arms = {}
    order = args.order.split(",")
    for name in order:
        if name == "default":
            report = run_arm(engine, default_path, args.turns, args.arm_limit)
            arms["default"] = report
        else:
            if stats_dir.exists():
                shutil.rmtree(stats_dir)
            stats_dir.mkdir(parents=True)
            report = run_arm(wrapper, adaptive_path, args.turns, args.arm_limit)
            arms["adaptive"] = report

    default = arms.get("default", {})
    adaptive = arms.get("adaptive", {})
    records = read_stats(stats_dir)
    coverage = child_coverage(records)
    summary = {
        "research": "J12 governor: native Rust hysteresis adaptive V8 memory saver vs default",
        "session_newer_pty_engine24_read_only": 1,
        "sequential_order": order,
        "turns_requested": args.turns,
        "lines_per_response": 1000,
        "max_prompt_tokens_env": 1_000_000,
        "engine_runtime_version": "v24.22.1",
        "engine_real_sha256": sha256_file(engine),
        "preload_sha256": sha256_file(preload),
        "wrapper_sha256": sha256_file(wrapper),
        "addon_sha256": sha256_file(HERE / "build" / "ozma_governor.node")
        if (HERE / "build" / "ozma_governor.node").is_file()
        else None,
        "default": arm_compact(default),
        "adaptive": arm_compact(adaptive),
        "runtime_stats_adaptive_processes": records,
        "child_coverage": coverage,
        "comparison": {},
        "gates": {},
    }
    if default and adaptive:
        d_peak = default.get("peak_pss_kib") or 0
        a_peak = adaptive.get("peak_pss_kib") or 0
        d_elapsed = default.get("elapsed_s") or 0.0
        a_elapsed = adaptive.get("elapsed_s") or 0.0
        peak_delta = a_peak - d_peak
        elapsed_delta = round(a_elapsed - d_elapsed, 3)
        peak_pct = round(((a_peak - d_peak) / d_peak * 100.0) if d_peak else 0.0, 3)
        elapsed_pct = round(
            ((a_elapsed - d_elapsed) / d_elapsed * 100.0) if d_elapsed else 0.0,
            3,
        )
        summary["comparison"] = {
            "peak_pss_kib_delta": peak_delta,
            "peak_pss_percent_change": peak_pct,
            "elapsed_s_delta": elapsed_delta,
            "elapsed_percent_change": elapsed_pct,
            "peak_rss_kib_delta": (adaptive.get("peak_rss_kib") or 0)
            - (default.get("peak_rss_kib") or 0),
            "last_turn_pss_kib_delta": (adaptive.get("last_turn_pss_kib") or 0)
            - (default.get("last_turn_pss_kib") or 0),
        }
        correctness = markers_and_accounting(default, adaptive)
        gates = {
            **correctness,
            "peak_pss_reduction_at_least_25pct": 1
            if d_peak and peak_pct <= -25.0
            else 0,
            "elapsed_increase_at_most_15pct": 1
            if d_elapsed and elapsed_pct <= 15.0
            else 0,
            "adaptive_child_coverage": coverage["child_coverage"],
            "child_high_triggers_positive": 1
            if coverage["child_high_triggers"] > 0
            else 0,
            "all_stats_numeric": coverage["all_values_numeric"],
        }
        summary["gates"] = gates
        summary["all_gates_passed"] = all(
            value == 1 for value in gates.values()
        )
    summary_path = output_dir / "governor_summary.json"
    write_json(summary_path, summary)
    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0 if summary.get("all_gates_passed") else 1


if __name__ == "__main__":
    raise SystemExit(main())
