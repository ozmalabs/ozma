#!/usr/bin/env python3
"""Aggregate the original J12 pair and three independent validation pairs.

All four pairs are always included, including any target or correctness
failure. Reads preserved reports only; does not modify pair outputs.
"""

from __future__ import annotations

import hashlib
import json
import statistics
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
RESULTS = HERE / "results"
VALIDATION = RESULTS / "validation"

PAIRS = [
    ("pair1_original_AB", RESULTS, "AB"),
    ("pair2_BA", VALIDATION / "pair_BA_1", "BA"),
    ("pair3_AB", VALIDATION / "pair_AB_2", "AB"),
    ("pair4_BA", VALIDATION / "pair_BA_3", "BA"),
]

FROZEN = {
    "high_bytes": 587202560,
    "low_bytes": 482344960,
    "max_duty_ms": 4000,
    "cooldown_ms": 15000,
    "interval_ms": 250,
}

SENSITIVE_ENV_NAMES = (
    "OZMA_GOVERNOR_HIGH_MIB",
    "OZMA_GOVERNOR_LOW_MIB",
    "OZMA_GOVERNOR_MAX_DUTY_MS",
    "OZMA_GOVERNOR_COOLDOWN_MS",
    "OZMA_GOVERNOR_INTERVAL_MS",
)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    digest.update(path.read_bytes())
    return digest.hexdigest()


def load_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def numeric_only(value: object) -> bool:
    if not isinstance(value, dict):
        return False
    return all(
        isinstance(item, (int, float)) and not isinstance(item, bool)
        for item in value.values()
    )


def read_stats(stats_dir: Path) -> list[dict]:
    records = []
    for path in sorted(stats_dir.glob("governor-*.json")):
        try:
            data = load_json(path)
        except (OSError, ValueError):
            continue
        if isinstance(data, dict):
            records.append(data)
    return records


def child_record(records: list[dict]) -> tuple[dict | None, dict | None]:
    by_pid = {
        int(item["pid"]): item for item in records if isinstance(item.get("pid"), int)
    }
    pairs = []
    for pid, child in by_pid.items():
        ppid = child.get("ppid")
        if isinstance(ppid, int) and ppid in by_pid and ppid != pid:
            pairs.append((by_pid[ppid], child))
    if not pairs:
        return None, None
    return max(pairs, key=lambda pair: (pair[1].get("samples", 0), pair[1].get("pid", 0)))


def row_byte_marker_rows(report: dict) -> list[tuple]:
    # Fields 0..10 describe turn, request/response markers, request/response
    # byte lengths, extra-request accounting and visible-marker checks.
    return [tuple(row[0:11]) for row in report.get("rows", [])]


def row_key_hash(report: dict) -> str:
    payload = json.dumps(
        {
            "rows": row_byte_marker_rows(report),
            "compaction": report.get("compaction"),
            "counts_distinct": report.get("counts_distinct"),
            "request_response_evidence": report.get("request_response_evidence"),
        },
        sort_keys=True,
    )
    return hashlib.sha256(payload.encode("utf-8")).hexdigest()


def metrics_for(report: dict) -> dict:
    rows = report.get("rows", [])
    peak_total = report.get("peak_pss_kib")
    peak_anon = max((row[12] for row in rows), default=None)
    last_total = report.get("last_turn_pss_kib")
    last_anon = rows[-1][12] if rows else None
    return {
        "completed": bool(report.get("completed")),
        "timed_out": bool(report.get("timed_out")),
        "failure": report.get("failure"),
        "turns_completed": report.get("turns_completed"),
        "elapsed_s": report.get("elapsed_s"),
        "peak_pss_kib": peak_total,
        "peak_pss_anon_kib": peak_anon,
        "peak_rss_kib": report.get("peak_rss_kib"),
        "last_turn_pss_kib": last_total,
        "last_turn_pss_anon_kib": last_anon,
        "baseline_memory": report.get("baseline_memory"),
        "markers": report.get("observed_output_markers"),
        "missing_markers": report.get("missing_markers"),
        "provider_requests": report.get("counts_distinct", {}).get(
            "provider_request_count"
        ),
        "server_responses": report.get("counts_distinct", {}).get(
            "server_response_count"
        ),
        "compaction_observed": report.get("compaction", {}).get("observed"),
        "compaction_drop_events": report.get("compaction", {}).get(
            "request_bytes_drop_events"
        ),
        "close_clean": report.get("close", {}).get("clean"),
        "close_method": report.get("close", {}).get("method"),
        "exit_status": report.get("close", {}).get("exit_status"),
        "workspace": report.get("workspace"),
        "row_hash": row_key_hash(report),
    }


def pct_change(b: float, a: float) -> float:
    return round((b - a) / a * 100.0, 3) if a else 0.0


def pair_result(
    label: str, directory: Path, order: str
) -> tuple[dict, dict | None, list[dict]]:
    default_path = directory / "governor_default.json"
    adaptive_path = directory / "governor_adaptive.json"
    issues: list[str] = []
    default = load_json(default_path) if default_path.is_file() else {}
    adaptive = load_json(adaptive_path) if adaptive_path.is_file() else {}
    if not default:
        issues.append("missing_default_report")
    if not adaptive:
        issues.append("missing_adaptive_report")
    d_metrics = metrics_for(default)
    a_metrics = metrics_for(adaptive)
    stats_dir = directory / "adaptive_runtime"
    records = read_stats(stats_dir) if stats_dir.is_dir() else []
    parent, child = child_record(records)

    frozen_ok = 0
    if records:
        frozen_ok = 1
        for record in records:
            for key, expected in FROZEN.items():
                if record.get(key) != expected:
                    frozen_ok = 0
                    issues.append(f"frozen_config_mismatch_{key}")
            if record.get("addon_loaded") != 1 or record.get("unsupported_engine") != 0:
                frozen_ok = 0
                issues.append("addon_not_loaded")
            if record.get("sample_errors") != 0:
                issues.append("sample_errors")
            if not numeric_only(record):
                issues.append("non_numeric_stats")
    else:
        issues.append("missing_runtime_stats")

    wrapper_path = directory / "wrappers" / "engine_governor.sh"
    wrapper_text = wrapper_path.read_text(encoding="utf-8") if wrapper_path.is_file() else ""
    wrapper_threshold_overrides = sum(
        1 for name in SENSITIVE_ENV_NAMES if name in wrapper_text
    )
    if wrapper_threshold_overrides:
        issues.append("wrapper_threshold_override")

    differences = {}
    for key in (
        "peak_pss_kib",
        "peak_pss_anon_kib",
        "elapsed_s",
        "peak_rss_kib",
        "last_turn_pss_kib",
        "last_turn_pss_anon_kib",
    ):
        a_val = d_metrics.get(key)
        b_val = a_metrics.get(key)
        if isinstance(a_val, (int, float)) and isinstance(b_val, (int, float)):
            differences[key] = {
                "default": a_val,
                "adaptive": b_val,
                "adaptive_minus_default": round(b_val - a_val, 3)
                if isinstance(b_val, float) or isinstance(a_val, float)
                else b_val - a_val,
            }
    peak_pss_pct = (
        pct_change(a_metrics["peak_pss_kib"], d_metrics["peak_pss_kib"])
        if d_metrics.get("peak_pss_kib") and a_metrics.get("peak_pss_kib")
        else None
    )
    peak_anon_pct = (
        pct_change(
            a_metrics["peak_pss_anon_kib"], d_metrics["peak_pss_anon_kib"]
        )
        if d_metrics.get("peak_pss_anon_kib")
        and a_metrics.get("peak_pss_anon_kib")
        else None
    )
    elapsed_pct = (
        pct_change(a_metrics["elapsed_s"], d_metrics["elapsed_s"])
        if d_metrics.get("elapsed_s") and a_metrics.get("elapsed_s")
        else None
    )
    if peak_pss_pct is not None:
        differences["peak_pss_kib"]["percent_change"] = peak_pss_pct
    if peak_anon_pct is not None:
        differences["peak_pss_anon_kib"]["percent_change"] = peak_anon_pct
    if elapsed_pct is not None:
        differences["elapsed_s"]["percent_change"] = elapsed_pct

    byte_marker_parity = (
        1 if row_byte_marker_rows(default) == row_byte_marker_rows(adaptive) else 0
    )
    compaction_parity = (
        1
        if default.get("compaction") == adaptive.get("compaction")
        and default.get("counts_distinct") == adaptive.get("counts_distinct")
        and default.get("request_response_evidence")
        == adaptive.get("request_response_evidence")
        else 0
    )
    both_clean = (
        1
        if d_metrics.get("close_clean") and a_metrics.get("close_clean")
        else 0
    )
    both_completed = (
        1 if d_metrics.get("completed") and a_metrics.get("completed") else 0
    )
    markers_100 = (
        1
        if d_metrics.get("markers") == 100 and a_metrics.get("markers") == 100
        else 0
    )
    child_coverage = (
        1
        if child
        and parent
        and child.get("ppid") == parent.get("pid")
        and child.get("addon_loaded") == 1
        and parent.get("addon_loaded") == 1
        and child.get("samples", 0) > 0
        and child.get("high_triggers", 0) > 0
        else 0
    )
    targets = {
        "peak_pss_reduction_at_least_25pct": 1
        if peak_pss_pct is not None and peak_pss_pct <= -25.0
        else 0,
        "peak_pss_anon_reduction_at_least_25pct": 1
        if peak_anon_pct is not None and peak_anon_pct <= -25.0
        else 0,
        "elapsed_increase_at_most_15pct": 1
        if elapsed_pct is not None and elapsed_pct <= 15.0
        else 0,
    }
    targets["both_targets_met_total_pss_and_time"] = (
        1
        if targets["peak_pss_reduction_at_least_25pct"]
        and targets["elapsed_increase_at_most_15pct"]
        else 0
    )
    targets["both_targets_met_anon_pss_and_time"] = (
        1
        if targets["peak_pss_anon_reduction_at_least_25pct"]
        and targets["elapsed_increase_at_most_15pct"]
        else 0
    )
    choices = {
        "pair_byte_marker_parity": byte_marker_parity,
        "pair_compaction_and_accounting_parity": compaction_parity,
        "both_clean_exit": both_clean,
        "both_completed": both_completed,
        "both_markers_100": markers_100,
        "frozen_policy_config": frozen_ok,
        "wrapper_no_threshold_overrides": 1 if wrapper_threshold_overrides == 0 else 0,
        "child_coverage": child_coverage,
    }
    for key, value in choices.items():
        if value != 1:
            issues.append(f"{key}_failed")

    load_path = directory / "load.json"
    load = None
    if load_path.is_file():
        raw = load_json(load_path)
        load = {
            "shared_load_monitored": 1,
            "wall_seconds": raw.get("wall_seconds"),
            "runner_environment_clean_fixed": raw.get("runner_environment_clean_fixed"),
            "runner_environment_keys": raw.get("runner_environment_keys"),
            "load_summary": raw.get("load_summary"),
            "run_pair_exit_code": raw.get("run_pair_exit_code"),
            "cpu_count": raw.get("cpu_count"),
        }
    else:
        load = {"shared_load_monitored": 0, "note": "original pair preceded load monitor"}

    result = {
        "label": label,
        "directory": str(directory.relative_to(HERE)),
        "order": order,
        "default": d_metrics,
        "adaptive": a_metrics,
        "paired_differences": differences,
        "targets": targets,
        "correctness": choices,
        "issues": issues,
        "frozen_config": FROZEN,
        "runtime_stats": {
            "processes_with_stats": len(records),
            "all_values_numeric": 1
            if records and all(numeric_only(item) for item in records)
            else 0,
            "child": child,
            "parent": parent,
        },
        "shared_load": load,
    }
    return result, load, records


def metric_summary(values: list[float]) -> dict:
    if not values:
        return {}
    return {
        "values": values,
        "median": round(statistics.median(values), 3),
        "min": round(min(values), 3),
        "max": round(max(values), 3),
        "range": round(max(values) - min(values), 3),
        "mean": round(sum(values) / len(values), 3),
    }


def main() -> int:
    pairs_out = []
    loads = []
    arm_reports = []
    for label, directory, order in PAIRS:
        if not directory.is_dir():
            pairs_out.append(
                {
                    "label": label,
                    "order": order,
                    "issues": ["missing_pair_directory"],
                    "targets": {},
                    "correctness": {},
                }
            )
            continue
        result, load, _records = pair_result(label, directory, order)
        pairs_out.append(result)
        if load is not None:
            loads.append({"label": label, **load})
        for name in ("default", "adaptive"):
            path = directory / f"governor_{name}.json"
            if path.is_file():
                arm_reports.append((label, name, load_json(path)))

    # Aggregate per metric and per target across all pairs present.
    metric_names = (
        "peak_pss_kib",
        "peak_pss_anon_kib",
        "elapsed_s",
        "peak_rss_kib",
        "last_turn_pss_kib",
        "last_turn_pss_anon_kib",
    )
    paired = {}
    for metric in metric_names:
        default_vals = []
        adaptive_vals = []
        diff_vals = []
        pct_vals = []
        for pair in pairs_out:
            entry = pair.get("paired_differences", {}).get(metric)
            if entry is None:
                continue
            default_vals.append(entry["default"])
            adaptive_vals.append(entry["adaptive"])
            diff_vals.append(entry["adaptive_minus_default"])
            if "percent_change" in entry:
                pct_vals.append(entry["percent_change"])
        paired[metric] = {
            "default": metric_summary(default_vals),
            "adaptive": metric_summary(adaptive_vals),
            "paired_difference_adaptive_minus_default": metric_summary(diff_vals),
            "paired_percent_change": metric_summary(pct_vals),
        }

    target_keys = (
        "peak_pss_reduction_at_least_25pct",
        "peak_pss_anon_reduction_at_least_25pct",
        "elapsed_increase_at_most_15pct",
        "both_targets_met_total_pss_and_time",
        "both_targets_met_anon_pss_and_time",
    )
    target_counts = {
        key: sum(
            1
            for pair in pairs_out
            if pair.get("targets", {}).get(key) == 1
        )
        for key in target_keys
    }
    correctness_keys = (
        "pair_byte_marker_parity",
        "pair_compaction_and_accounting_parity",
        "both_clean_exit",
        "both_completed",
        "both_markers_100",
        "frozen_policy_config",
        "wrapper_no_threshold_overrides",
        "child_coverage",
    )
    correctness_counts = {
        key: sum(
            1
            for pair in pairs_out
            if pair.get("correctness", {}).get(key) == 1
        )
        for key in correctness_keys
    }

    telemetry_fields = (
        "samples",
        "high_triggers",
        "low_restores",
        "duty_restores",
        "cooldown_blocks",
        "cooldown_expirations",
        "active_ms_total",
        "max_active_ms",
        "peak_pressure_bytes",
        "peak_anon_bytes",
        "exit_restores",
    )
    telemetry_aggregate = {}
    for field in telemetry_fields:
        values = []
        for pair in pairs_out:
            child = pair.get("runtime_stats", {}).get("child")
            if isinstance(child, dict) and isinstance(child.get(field), (int, float)):
                values.append(child[field])
        telemetry_aggregate[field] = metric_summary(values)
    parent_triggers = [
        pair.get("runtime_stats", {}).get("parent", {}).get("high_triggers", 0)
        for pair in pairs_out
        if isinstance(pair.get("runtime_stats", {}).get("parent"), dict)
    ]
    telemetry_aggregate["parent_high_triggers"] = metric_summary(parent_triggers)
    telemetry_aggregate["child_final_mode_zero_count"] = sum(
        1
        for pair in pairs_out
        if isinstance(pair.get("runtime_stats", {}).get("child"), dict)
        and pair["runtime_stats"]["child"].get("mode") == 0
    )
    telemetry_aggregate["child_final_enabled_zero_count"] = sum(
        1
        for pair in pairs_out
        if isinstance(pair.get("runtime_stats", {}).get("child"), dict)
        and pair["runtime_stats"]["child"].get("enabled") == 0
    )

    compaction_summary = {
        "pairs_with_identical_default_adaptive_compaction": sum(
            1
            for pair in pairs_out
            if pair.get("correctness", {}).get(
                "pair_compaction_and_accounting_parity"
            )
            == 1
        ),
        "pairs_with_compaction_observed": sum(
            1
            for pair in pairs_out
            if pair.get("default", {}).get("compaction_observed") is True
            and pair.get("adaptive", {}).get("compaction_observed") is True
        ),
        "all_arms_compaction": {
            "original_default": pairs_out[0].get("default", {}).get(
                "compaction_drop_events"
            )
            if pairs_out
            else None,
            "original_adaptive": pairs_out[0].get("adaptive", {}).get(
                "compaction_drop_events"
            )
            if pairs_out
            else None,
        },
    }

    # Global exact byte/marker parity across all 8 arms and identity checks.
    row_hashes = {row_key_hash(report) for _label, _arm, report in arm_reports}
    arm_identity_fields = (
        "entry",
        "model",
        "provider",
        "turns_requested",
        "lines_per_response",
        "max_prompt_tokens_env",
        "engine_runtime_version",
        "node_options",
    )
    identity_signatures = set()
    network_signatures = set()
    credential_signatures = set()
    for _label, _arm, report in arm_reports:
        identity_signatures.add(
            tuple(json.dumps(report.get(field), sort_keys=True) for field in arm_identity_fields)
        )
        network_signatures.add(json.dumps(report.get("network"), sort_keys=True))
        credential_signatures.add(
            json.dumps(
                {
                    "credentials": report.get("credentials"),
                    "tool_grants": report.get("tool_grants"),
                },
                sort_keys=True,
            )
        )
    all_arms_exact_byte_marker_parity = 1 if len(row_hashes) == 1 and len(arm_reports) == 8 else 0
    external_env_differences = 0
    if len(identity_signatures) != 1:
        external_env_differences += 1
    if len(network_signatures) != 1:
        external_env_differences += 1
    if len(credential_signatures) != 1:
        external_env_differences += 1

    # Frozen policy source hashes relative to original verification.
    verification_path = RESULTS / "verification.json"
    verification = load_json(verification_path) if verification_path.is_file() else {}
    current_preload = sha256_file(HERE / "preload.cjs")
    current_addon = sha256_file(HERE / "build" / "ozma_governor.node")
    policy_unchanged = (
        1
        if verification.get("preload_sha256") == current_preload
        and verification.get("addon_sha256") == current_addon
        else 0
    )

    failures = []
    for pair in pairs_out:
        for issue in pair.get("issues", []):
            failures.append({"label": pair.get("label"), "issue": issue})
        for key, value in pair.get("targets", {}).items():
            if key.startswith("both_targets") and value != 1:
                failures.append({"label": pair.get("label"), "issue": f"target_not_met_{key}"})

    try:
        load_avg_now = [round(item, 3) for item in __import__("os").getloadavg()]
    except OSError:
        load_avg_now = []

    aggregate = {
        "research": "Independent validation: 4 balanced 100x1000 pairs (original AB + new BA AB BA), frozen governor policy",
        "frozen_policy": FROZEN,
        "policy_source_unchanged_from_original_verification": policy_unchanged,
        "preload_sha256": current_preload,
        "addon_sha256": current_addon,
        "pair_count": len(pairs_out),
        "pairs_included": [pair.get("label") for pair in pairs_out],
        "pairs_excluded": 0,
        "sequential_pair_order": [pair.get("order") for pair in pairs_out],
        "pairs": pairs_out,
        "paired_metric_aggregate": paired,
        "telemetry_aggregate": telemetry_aggregate,
        "compaction_summary": compaction_summary,
        "target_counts_across_4_pairs": target_counts,
        "correctness_counts_across_4_pairs": correctness_counts,
        "all_arms_exact_byte_marker_parity": all_arms_exact_byte_marker_parity,
        "unique_arm_row_hashes": len(row_hashes),
        "external_env_identity_fields": list(arm_identity_fields),
        "external_env_differences": external_env_differences,
        "all_arms_same_identity": 1 if len(identity_signatures) == 1 else 0,
        "all_arms_same_network": 1 if len(network_signatures) == 1 else 0,
        "all_arms_same_credentials_and_tools": 1
        if len(credential_signatures) == 1
        else 0,
        "shared_load": loads,
        "host_load_at_aggregate": load_avg_now,
        "failures_and_issues": failures,
        "never_excluded_failures": 1,
    }
    out = VALIDATION / "aggregate.json"
    out.write_text(json.dumps(aggregate, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(json.dumps(aggregate, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
