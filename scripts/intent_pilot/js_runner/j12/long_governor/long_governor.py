#!/usr/bin/env python3
"""J12 long governor trial: one 650-turn, 1000-line adaptive PTY arm.

Writes only under j12/long_governor/ (plus disposable /tmp/opencode directories
cleaned by the reused read-only sustained runner). It imports and calls the
completed ../sustained/sustained.py read-only, reusing its original 1.0.63
npm-loader fixture, 1M-token loopback provider, verified Node 24 host,
checks and failure-preserving report writer.

No default arm is rerun: the comparison reads the existing stored
../sustained/results/sustained_default.json. The existing, unmodified governor
preload and already-built addon are loaded only into the adaptive arm through
a generated wrapper, with default 560/460 MiB, 4 s, 15 s, 250 ms settings.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import re
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SUSTAINED_PATH = HERE.parent / "sustained" / "sustained.py"
GOVERNOR_DIR = HERE.parent / "governor"
PRELOAD_PATH = GOVERNOR_DIR / "preload.cjs"
ADDON_PATH = GOVERNOR_DIR / "build" / "ozma_governor.node"
SUSTAINED_DEFAULT = HERE.parent / "sustained" / "results" / "sustained_default.json"

SUSTAINED_SHA256 = "e2a538e3ab789c03bb6634099c425e847522becffa4acea9e61484ceb370a8ca"
DEFAULT_SHA256 = "842210dddb3c9d5398ffd2e84e0482a1d71347a1fa711d1d966527ff5cf8689f"
PRELOAD_SHA256 = "82207726b9c4b04da2c00054dd215a298682a82ff0fc3baf8d90c325398f9258"
ADDON_SHA256 = "1acf7195d58e431e554c9fe095b9aad9848688c244fb8c9a7fe91052c511d6c9"
GOVERNOR_SOURCE_PINS = {
    "src/lib.rs": "2bddb0084f56ea64a895667b56d40574c30ed611aac05dcedc20153feb873c90",
    "csrc/governor_addon.cc": "6d37f627787605ae45d0163513ed33f9005614da3e75871e4b98d6a286762ecb",
    "csrc/governor_ffi.h": "dce6cf1d36958ae4a1bf1eb86d10309c260b8f208ef0871ec08152edde8ce212",
}
EXPECTED_GOVERNOR_CONFIG = {
    "high_bytes": 560 * 1024 * 1024,
    "low_bytes": 460 * 1024 * 1024,
    "max_duty_ms": 4000,
    "cooldown_ms": 15000,
    "interval_ms": 250,
}

LIMITS = [
    "Separate J12 follow-up under j12/long_governor/ only; no sibling evidence, governor source/policy, preload defaults, addon, host or package was edited or rebuilt.",
    "Single adaptive arm reused read-only ../sustained/sustained.py and compared against stored ../sustained/results/sustained_default.json (default was not rerun).",
    "One shared-host single pair; concurrent host load and temporal/drift effects are not controlled, so elapsed and memory deltas are exploratory, not a stable median or causal production claim.",
    "Synthetic deterministic Anthropic Messages loopback model only; no real inference, credentials, tools, file edits, GitHub token, API key or bearer token.",
    "Governor stats are low-frequency (250 ms) cumulative numeric counters written at process exit; transient peaks and exact transition timestamps are not captured.",
    "Network denial applies only inside each arm's private unshare -Urn user/network namespace.",
]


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


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def load_sustained():
    if sha256_file(SUSTAINED_PATH) != SUSTAINED_SHA256:
        raise SystemExit("read-only sustained.py hash changed")
    spec = importlib.util.spec_from_file_location("sustained_readonly", SUSTAINED_PATH)
    if spec is None or spec.loader is None:
        raise SystemExit("cannot load read-only sustained.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def verify_frozen() -> dict:
    problems = []
    if sha256_file(SUSTAINED_PATH) != SUSTAINED_SHA256:
        problems.append("sustained.py hash changed")
    if sha256_file(PRELOAD_PATH) != PRELOAD_SHA256:
        problems.append("governor preload.cjs hash changed")
    if sha256_file(ADDON_PATH) != ADDON_SHA256:
        problems.append("governor addon hash changed")
    source_hashes = {}
    for relative, expected in GOVERNOR_SOURCE_PINS.items():
        actual = sha256_file(GOVERNOR_DIR / relative)
        source_hashes[relative] = actual
        if actual != expected:
            problems.append(f"governor source changed: {relative}")
    if problems:
        raise SystemExit("; ".join(problems))
    return {
        "sustained_py_sha256": SUSTAINED_SHA256,
        "preload_cjs_sha256": PRELOAD_SHA256,
        "addon_sha256": ADDON_SHA256,
        "gov_source_sha256": source_hashes,
        "defaults_sha256_frozen": True,
        "no_rebuild": True,
    }


def make_wrapper(path: Path, engine: Path, preload: Path, stats_dir: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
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


def numeric_only(value: object) -> bool:
    return isinstance(value, dict) and all(
        isinstance(item, (int, float)) and not isinstance(item, bool)
        for item in value.values()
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


def validate_governor_stats(records: list[dict]) -> dict:
    errors: list[str] = []
    if not records:
        errors.append("no_governor_stats_files")
    if records and not all(numeric_only(item) for item in records):
        errors.append("non_numeric_governor_stats")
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
            key=lambda pair: (
                pair[1].get("samples", 0),
                pair[1].get("high_triggers", 0),
                pair[1].get("pid", 0),
            ),
        )
    if child is None:
        errors.append("no_parent_child_stats_pair")
    else:
        if child.get("main_thread") != 1 or child.get("worker_thread") != 0:
            errors.append("app_child_not_main_thread")
        if child.get("addon_loaded") != 1 or child.get("init_status") != 1:
            errors.append("app_child_addon_not_initialized")
        if child.get("samples", 0) <= 0:
            errors.append("app_child_no_samples")
        if child.get("high_triggers", 0) <= 0:
            errors.append("app_child_no_high_triggers")
        if child.get("apply_on_ok", 0) < child.get("high_triggers", 0):
            errors.append("app_child_apply_on_count_mismatch")
        normal_restores = sum(
            int(child.get(key, 0))
            for key in ("low_restores", "duty_restores", "manual_restores")
        )
        restore_transitions = normal_restores + int(child.get("exit_restores", 0))
        if restore_transitions <= 0:
            errors.append("app_child_no_restore_transitions")
        if child.get("apply_off_ok", 0) < normal_restores:
            errors.append("app_child_apply_off_count_mismatch")
        if child.get("active_ms_total", 0) <= 0:
            errors.append("app_child_no_active_time")
        if child.get("apply_failures", 0) != 0:
            errors.append("app_child_apply_failures")
        if child.get("mode") != 0 or child.get("enabled") != 0:
            errors.append("app_child_not_restored_at_exit")
        for key, expected in EXPECTED_GOVERNOR_CONFIG.items():
            if child.get(key) != expected:
                errors.append(f"app_child_unexpected_{key}")
        if parent is not None and parent.get("addon_loaded") != 1:
            errors.append("loader_parent_addon_not_loaded")
    child_summary = {}
    if child is not None:
        for key in (
            "pid",
            "ppid",
            "main_thread",
            "worker_thread",
            "addon_loaded",
            "init_status",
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
            "peak_anon_bytes",
            "state",
            "mode",
            "enabled",
            "high_bytes",
            "low_bytes",
            "max_duty_ms",
            "cooldown_ms",
            "interval_ms",
        ):
            child_summary[key] = child.get(key)
    parent_summary = {}
    if parent is not None:
        parent_summary = {
            key: parent.get(key)
            for key in (
                "pid",
                "ppid",
                "addon_loaded",
                "init_status",
                "samples",
                "high_triggers",
                "low_restores",
                "apply_on_ok",
                "apply_off_ok",
                "apply_failures",
                "mode",
                "enabled",
            )
        }
    return {
        "ok": not errors,
        "errors": errors,
        "processes_with_stats": len(records),
        "parent_child_pairs": len(pairs),
        "all_values_numeric": bool(records) and all(numeric_only(item) for item in records),
        "child_coverage": 1 if child is not None else 0,
        "child_ppid_matches_parent": (
            1 if parent is not None and child is not None and child.get("ppid") == parent.get("pid") else 0
        ),
        "expected_default_config": EXPECTED_GOVERNOR_CONFIG,
        "app_child": child_summary,
        "loader_parent": parent_summary,
    }


def exact_marker_comparison(adaptive: dict, default: dict) -> dict:
    def visible_markers(report: dict) -> list[tuple]:
        return [
            (row[0], row[15], bool(row[16]))
            for row in report.get("rows", [])
        ]

    def request_response(report: dict) -> list[tuple]:
        return [
            (
                row[0],
                row[4],
                bool(row[5]),
                row[6],
                row[7],
                row[8],
                row[9],
                row[11],
                row[12],
                row[14],
                row[15],
                bool(row[16]),
            )
            for row in report.get("rows", [])
        ]

    adaptive_markers = visible_markers(adaptive)
    default_markers = visible_markers(default)
    adaptive_rr = request_response(adaptive)
    default_rr = request_response(default)
    return {
        "visible_marker_rows_equal": 1 if adaptive_markers == default_markers else 0,
        "visible_marker_rows_count_adaptive": len(adaptive_markers),
        "visible_marker_rows_count_default": len(default_markers),
        "request_response_rows_equal": 1 if adaptive_rr == default_rr else 0,
        "request_response_rows_count_adaptive": len(adaptive_rr),
        "request_response_rows_count_default": len(default_rr),
        "request_response_fields_compared": [
            "turn",
            "request_marker",
            "request_marker_in_body",
            "new_requests",
            "auxiliary_requests",
            "extra_requests",
            "request_bytes",
            "response_marker",
            "response_bytes",
            "server_response_count",
            "visible_marker",
            "visible_ok",
        ],
        "timestamps_excluded_from_equality": 1,
        "request_timestamps_present": 1
        if all(isinstance(row[10], str) and row[10] for row in adaptive.get("rows", []))
        else 0,
        "response_timestamps_present": 1
        if all(isinstance(row[13], str) and row[13] for row in adaptive.get("rows", []))
        else 0,
    }


def compaction_comparison(adaptive: dict, default: dict) -> dict:
    def part(report: dict) -> dict:
        compaction = report.get("compaction", {})
        return {
            "observed": compaction.get("observed"),
            "detected_events": compaction.get("detected_events"),
            "detected_by_request_bytes_drop": compaction.get("detected_by_request_bytes_drop"),
            "event_types": compaction.get("event_types"),
            "events": compaction.get("events"),
            "compaction_start_count": compaction.get("compaction_start_count"),
            "compaction_complete_count": compaction.get("compaction_complete_count"),
            "compaction_event_count": compaction.get("compaction_event_count"),
            "truncation_event_count": compaction.get("truncation_event_count"),
            "other_event_count": compaction.get("other_event_count"),
            "all_event_count": compaction.get("all_event_count"),
            "event_counts": compaction.get("event_counts"),
            "compaction_extra_requests": compaction.get("compaction_extra_requests"),
            "unaccounted_extra_requests": compaction.get("unaccounted_extra_requests"),
            "compaction_associated_request_bytes_drops": compaction.get(
                "compaction_associated_request_bytes_drops"
            ),
            "request_bytes_drop_events": compaction.get("request_bytes_drop_events"),
            "other_request_bytes_drops": compaction.get("other_request_bytes_drops"),
            "first_request_bytes": compaction.get("first_request_bytes"),
            "last_request_bytes": compaction.get("last_request_bytes"),
            "max_request_bytes_drop": compaction.get("max_request_bytes_drop"),
        }

    adaptive_part = part(adaptive)
    default_part = part(default)
    return {
        "adaptive": adaptive_part,
        "default": default_part,
        "equal": 1 if adaptive_part == default_part else 0,
        "compaction_equal_separately": 1
        if (
            adaptive_part.get("event_counts", {}).get("session.compaction_start")
            == default_part.get("event_counts", {}).get("session.compaction_start")
            and adaptive_part.get("event_counts", {}).get("session.compaction_complete")
            == default_part.get("event_counts", {}).get("session.compaction_complete")
            and adaptive_part.get("compaction_associated_request_bytes_drops")
            == default_part.get("compaction_associated_request_bytes_drops")
            and adaptive_part.get("compaction_extra_requests")
            == default_part.get("compaction_extra_requests")
            and adaptive_part.get("unaccounted_extra_requests")
            == default_part.get("unaccounted_extra_requests")
        )
        else 0,
        "truncation_equal_separately": 1
        if adaptive_part.get("truncation_event_count")
        == default_part.get("truncation_event_count")
        else 0,
    }


def compare_to_default(adaptive: dict, default: dict) -> dict:
    def counts(report: dict) -> dict:
        keys = (
            "turn_completion_request_count",
            "matched_completion_response_count",
            "provider_request_count",
            "server_response_count",
            "server_response_generated_count",
            "total_http_provider_request_count",
            "total_http_response_delivered_count",
            "auxiliary_count_tokens_request_count",
            "other_request_count",
            "extra_provider_request_count",
            "compaction_extra_request_count",
            "unaccounted_extra_provider_request_count",
            "provider_requests_without_completed_output",
            "observed_output_marker_count",
            "request_count_ok",
            "response_count_ok",
            "output_marker_count_ok",
        )
        return {key: report.get("counts_distinct", {}).get(key) for key in keys}

    adaptive_counts = counts(adaptive)
    default_counts = counts(default)
    def metric(report: dict, key: str):
        return report.get(key)

    a_elapsed = float(adaptive.get("elapsed_s") or 0)
    d_elapsed = float(default.get("elapsed_s") or 0)
    a_peak = float(adaptive.get("peak_pss_kib") or 0)
    d_peak = float(default.get("peak_pss_kib") or 0)
    a_rss = float(adaptive.get("peak_rss_kib") or 0)
    d_rss = float(default.get("peak_rss_kib") or 0)
    a_last = float(adaptive.get("last_turn_pss_kib") or 0)
    d_last = float(default.get("last_turn_pss_kib") or 0)
    return {
        "default_source": "../sustained/results/sustained_default.json",
        "default_rerun": False,
        "counts": {
            "adaptive": adaptive_counts,
            "default": default_counts,
            "equal": 1 if adaptive_counts == default_counts else 0,
        },
        "compaction_and_truncation": compaction_comparison(adaptive, default),
        "markers_and_request_response": exact_marker_comparison(adaptive, default),
        "metrics": {
            "elapsed_s": {
                "adaptive": a_elapsed,
                "default": d_elapsed,
                "delta": round(a_elapsed - d_elapsed, 3),
                "percent": round(((a_elapsed - d_elapsed) / d_elapsed) * 100, 3)
                if d_elapsed
                else None,
            },
            "peak_pss_kib": {
                "adaptive": metric(adaptive, "peak_pss_kib"),
                "default": metric(default, "peak_pss_kib"),
                "delta": a_peak - d_peak,
                "percent": round(((a_peak - d_peak) / d_peak) * 100, 3) if d_peak else None,
            },
            "peak_rss_kib": {
                "adaptive": metric(adaptive, "peak_rss_kib"),
                "default": metric(default, "peak_rss_kib"),
                "delta": a_rss - d_rss,
            },
            "last_turn_pss_kib": {
                "adaptive": metric(adaptive, "last_turn_pss_kib"),
                "default": metric(default, "last_turn_pss_kib"),
                "delta": a_last - d_last,
            },
            "peak_anon_pss_kib": {
                "adaptive": max(
                    (cp.get("pss_anon_kib", 0) for cp in adaptive.get("checkpoints", [])),
                    default=0,
                ),
                "default": max(
                    (cp.get("pss_anon_kib", 0) for cp in default.get("checkpoints", [])),
                    default=0,
                ),
            },
        },
        "clean_exit": {
            "adaptive": adaptive.get("close"),
            "default": default.get("close"),
            "both_clean": 1
            if adaptive.get("close", {}).get("clean")
            and default.get("close", {}).get("clean")
            else 0,
        },
        "request_response_evidence": {
            "adaptive": adaptive.get("request_response_evidence"),
            "default": default.get("request_response_evidence"),
        },
    }


def gate_results(report: dict, governor: dict, comparison: dict) -> list[str]:
    errors: list[str] = []
    if not report.get("completed"):
        errors.append("adaptive_arm_not_completed")
    if report.get("failure"):
        errors.append(f"failure:{report.get('failure')}")
    if report.get("turns_completed") != report.get("turns_requested"):
        errors.append("turn_count_incomplete")
    if report.get("observed_output_markers") != report.get("turns_requested"):
        errors.append("visible_marker_count_incomplete")
    if report.get("missing_markers"):
        errors.append("visible_markers_missing")
    if report.get("close", {}).get("method") != "/exit":
        errors.append("exit_method_not_exit")
    if report.get("close", {}).get("clean") is not True:
        errors.append("unclean_exit")
    counts = report.get("counts_distinct", {})
    for key in ("request_count_ok", "response_count_ok", "output_marker_count_ok"):
        if counts.get(key) is not True:
            errors.append(f"counts_{key}_false")
    if counts.get("unaccounted_extra_provider_request_count") != 0:
        errors.append("unaccounted_extra_requests")
    if report.get("workspace", {}).get("disposable_cleaned") is not True:
        errors.append("disposable_not_cleaned")
    if report.get("workspace", {}).get("workdir_unchanged") is not True:
        errors.append("workdir_changed")
    if report.get("workspace", {}).get("trusted_folder_persisted") is not False:
        errors.append("trusted_folder_persisted")
    if not governor.get("ok"):
        errors.extend(f"governor:{item}" for item in governor.get("errors", []))
    if comparison.get("markers_and_request_response", {}).get("visible_marker_rows_equal") != 1:
        errors.append("visible_marker_sequence_differs_from_default")
    if comparison.get("markers_and_request_response", {}).get("request_response_rows_equal") != 1:
        errors.append("request_response_rows_differ_from_default")
    if comparison.get("markers_and_request_response", {}).get("request_timestamps_present") != 1:
        errors.append("request_timestamps_missing")
    if comparison.get("markers_and_request_response", {}).get("response_timestamps_present") != 1:
        errors.append("response_timestamps_missing")
    if comparison.get("counts", {}).get("equal") != 1:
        errors.append("request_response_counts_differ_from_default")
    if comparison.get("compaction_and_truncation", {}).get("compaction_equal_separately") != 1:
        errors.append("compaction_accounting_differs_from_default")
    if comparison.get("compaction_and_truncation", {}).get("truncation_equal_separately") != 1:
        errors.append("truncation_accounting_differs_from_default")
    if comparison.get("clean_exit", {}).get("both_clean") != 1:
        errors.append("default_or_adaptive_exit_not_clean")
    return errors


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    tmp.replace(path)


def main(argv: list[str] | None = None) -> int:
    sys.path.insert(0, str(HERE.parent / "sustained"))
    sustained = load_sustained()
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine24", type=Path, default=sustained.DEFAULT_ENGINE24)
    parser.add_argument("--package", type=Path, default=sustained.DEFAULT_PACKAGE)
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--arm-limit", type=float, default=sustained.ARM_LIMIT)
    parser.add_argument("--lines", type=int, default=sustained.LINES)
    parser.add_argument("--turns", type=int, default=sustained.TURNS)
    parser.add_argument("--settle", type=float, default=0.02)
    parser.add_argument("--checkpoint-every", type=int, default=10)
    parser.add_argument("--output", type=Path, default=None)
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)

    results_dir = args.results_dir.resolve()
    results_dir.mkdir(parents=True, exist_ok=True)
    output_path = (
        args.output.resolve()
        if args.output is not None
        else results_dir / "long_governor_adaptive.json"
    )
    if output_path.exists():
        raise SystemExit(f"refusing to overwrite existing report: {output_path.name}")
    stats_dir = results_dir / "adaptive_runtime"
    if stats_dir.exists():
        raise SystemExit(f"refusing to reuse existing stats dir: {stats_dir.name}")
    wrapper_path = results_dir / "wrappers" / "engine_governor_long.sh"
    if wrapper_path.exists():
        raise SystemExit(f"refusing to overwrite existing wrapper: {wrapper_path.name}")

    frozen = verify_frozen()
    engine = args.engine24.resolve(strict=True)
    package_root = args.package.resolve(strict=True)
    pin_info = sustained.verify_pins(engine, package_root)
    if pin_info["pty_engine24"]["sha256_before"] != sustained.PTY_ENGINE24_EXPECTED_SHA256:
        raise SystemExit("read-only pty_engine24.py hash changed")
    if not SUSTAINED_DEFAULT.is_file():
        raise SystemExit("stored default report missing")
    if sha256_file(SUSTAINED_DEFAULT) != DEFAULT_SHA256:
        raise SystemExit("stored default report hash changed; refusing to rerun or overwrite")
    default_report = json.loads(SUSTAINED_DEFAULT.read_text(encoding="utf-8"))
    network = sustained.pty_engine24.enforce_network_policy()
    make_wrapper(wrapper_path, engine, PRELOAD_PATH, stats_dir)
    wrapper_sha_before = sha256_file(wrapper_path)
    prompt_sha_before = sha256_file(PRELOAD_PATH)
    addon_sha_before = sha256_file(ADDON_PATH)

    report = sustained.run_arm(
        arm="default",
        turns=args.turns,
        lines=args.lines,
        settle=args.settle,
        arm_limit=args.arm_limit,
        checkpoint_every=args.checkpoint_every,
        results_dir=results_dir,
        output_path=output_path,
        engine=wrapper_path,
        loader=package_root / "npm-loader.js",
        network=network,
        pin_info=pin_info,
    )
    after = sustained.verify_after(engine, package_root, pin_info)
    after["wrapper_sha256_before"] = wrapper_sha_before
    after["wrapper_sha256_after"] = sha256_file(wrapper_path)
    after["wrapper_unchanged"] = after["wrapper_sha256_before"] == after["wrapper_sha256_after"]
    after["preload_sha256_after"] = sha256_file(PRELOAD_PATH)
    after["preload_unchanged"] = (
        prompt_sha_before == after["preload_sha256_after"] == PRELOAD_SHA256
    )
    after["addon_sha256_after"] = sha256_file(ADDON_PATH)
    after["addon_unchanged"] = addon_sha_before == after["addon_sha256_after"] == ADDON_SHA256
    after["governor_sources_unchanged"] = all(
        sha256_file(GOVERNOR_DIR / relative) == expected
        for relative, expected in GOVERNOR_SOURCE_PINS.items()
    )
    after["sustained_py_sha256_after"] = sha256_file(SUSTAINED_PATH)
    after["sustained_py_unchanged"] = after["sustained_py_sha256_after"] == SUSTAINED_SHA256
    after["default_report_sha256_after"] = sha256_file(SUSTAINED_DEFAULT)
    after["default_report_unchanged"] = after["default_report_sha256_after"] == DEFAULT_SHA256
    report["integrity_after"] = after
    stats_records = read_stats(stats_dir)
    governor = validate_governor_stats(stats_records)
    governor["stats_files"] = [path.name for path in sorted(stats_dir.glob("governor-*.json"))]
    governor["stats_dir_relative"] = "results/adaptive_runtime"
    governor["stats_records"] = stats_records
    comparison = compare_to_default(report, default_report)
    gates = gate_results(report, governor, comparison)
    if not (
        after.get("package_unchanged")
        and after.get("pty_engine24_unchanged")
        and after.get("wrapper_unchanged")
        and after.get("preload_unchanged")
        and after.get("addon_unchanged")
        and after.get("governor_sources_unchanged")
        and after.get("sustained_py_unchanged")
        and after.get("default_report_unchanged")
    ):
        gates.append("integrity_after_failed")
    report["arm"] = "long_governor_adaptive"
    report["underlying_sustained_arm"] = "default"
    report["governor"] = {
        "name": "J12 native hysteresis memory-saver governor",
        "preload_relative": "../governor/preload.cjs",
        "addon_relative": "../governor/build/ozma_governor.node",
        "frozen_pins": frozen,
        "defaults": dict(EXPECTED_GOVERNOR_CONFIG),
        "policy_or_source_changed": False,
        "rebuilt": False,
        "validation": governor,
    }
    report["comparison_to_sustained_default"] = comparison
    report["long_governor_gates"] = {"ok": not gates, "errors": gates}
    report["limits"] = [
        *sustained.LIMITS,
        *LIMITS,
    ]
    report["partial_preserved"] = not bool(report.get("completed"))
    sustained.write_json(output_path, sustained.sanitize_report(report))
    if not report.get("completed"):
        partial_path = results_dir / sustained.ARM_PARTIAL_NAMES["default"]
        sustained.write_json(partial_path, sustained.sanitize_report(report))
    print(
        json.dumps(
            {
                "completed": report.get("completed"),
                "gates_ok": not gates,
                "gate_errors": gates,
                "turns_completed": report.get("turns_completed"),
                "visible_markers": report.get("observed_output_markers"),
                "requests": report.get("counts_distinct", {}).get("provider_request_count"),
                "responses": report.get("counts_distinct", {}).get("server_response_count"),
                "extras": report.get("counts_distinct", {}).get("extra_provider_request_count"),
                "elapsed_s": report.get("elapsed_s"),
                "peak_pss_kib": report.get("peak_pss_kib"),
                "default_peak_pss_kib": default_report.get("peak_pss_kib"),
                "apps_child_transitions": {
                    "high_triggers": governor.get("app_child", {}).get("high_triggers"),
                    "low_restores": governor.get("app_child", {}).get("low_restores"),
                    "duty_restores": governor.get("app_child", {}).get("duty_restores"),
                    "exit_restores": governor.get("app_child", {}).get("exit_restores"),
                    "active_ms_total": governor.get("app_child", {}).get("active_ms_total"),
                },
            },
            indent=2,
            sort_keys=True,
        )
    )
    return 0 if not gates else 1


if __name__ == "__main__":
    raise SystemExit(main())
