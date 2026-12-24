#!/usr/bin/python3
"""Compact and verify raw W6 matched diagnostic results.

Usage:
    python3 compact.py INPUT_DIR OUTPUT_DIR

The compactor reads sanitized raw arm checkpoints below INPUT_DIR/arms, verifies
the expected per-scenario schedule, extracts compact 1 Hz sample series and arm
metrics, computes matched A/A noise maxima and descriptive A-vs-B/C paired
differences, and writes compact arm/sample files plus summary.json and
summary.md.  It reports descriptive measurements only and makes no claims.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import math
import os
import re
import statistics
import sys
from pathlib import Path
from typing import Any, Iterable

SCHEMA = "ozma.w6.matched.compact.v1"
ARM_SCHEMA = "ozma.w6.matched.arm.v1"
SAMPLES_SCHEMA = "ozma.w6.matched.compact.samples.v1"

IMPLEMENTATIONS = ("native", "package")
SEQUENCES = ("mixed", "read-only")
LIFECYCLES = ("cold", "warm")
ARM_ROLES = ("A", "B", "C")
PERMUTATIONS = (
    ("A", "B", "C"),
    ("A", "C", "B"),
    ("B", "A", "C"),
    ("B", "C", "A"),
    ("C", "A", "B"),
    ("C", "B", "A"),
)
NOISE_PAIRS = 6
ABC_BLOCKS = 6
FIXED_WINDOW_SECONDS = 5.0

METRIC_KEYS = (
    "integrated_pss_mib_seconds",
    "fixed_5s_integrated_pss_mib_seconds",
    "steady_median_pss_mib",
    "channel_switch_p95_ms",
    "completion_median_ms",
)
METRIC_LABELS = {
    "integrated_pss_mib_seconds": "Integrated PSS (MiB·s)",
    "fixed_5s_integrated_pss_mib_seconds": "Fixed 5 s PSS (MiB·s)",
    "steady_median_pss_mib": "Steady median PSS (MiB)",
    "channel_switch_p95_ms": "Switch p95 (ms)",
    "completion_median_ms": "Completion median (ms)",
}

# Sanitization patterns mirror the runner's checkpoint sanitizer.
SECRET_KEY_RE = re.compile(
    r"(?:^|[_-])(?:token|secret|password|passwd|cookie|authorization|"
    r"api_?key|credential|private_?key|session_?key|set_cookie)(?:$|[_-])",
    re.IGNORECASE,
)
SECRET_QUERY_RE = re.compile(
    r"(?:token|secret|password|passwd|key|signature|sig|auth|code|session)",
    re.IGNORECASE,
)
BEARER_RE = re.compile(r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]+")
URL_USERINFO_RE = re.compile(r"(https?://)([^/\s:@]+):([^/\s@]+)@")
SECRET_ASSIGN_RE = re.compile(
    r"(?i)\b(token|secret|password|passwd|api_?key|cookie|authorization|"
    r"credential|private_?key)\b(\s*[=:]\s*)([^\s&,;]+)"
)


# ---------------------------------------------------------------------------
# Sanitization and small utilities


def utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds")


def sanitize_text(value: Any) -> str:
    text = str(value)
    text = re.sub(r"\b(?:Ada|[ab]-[1-5](?:-edited)?)\b", "[fixture]", text)
    text = BEARER_RE.sub("Bearer [REDACTED]", text)
    text = URL_USERINFO_RE.sub(r"\1[REDACTED]@", text)

    def redact_query(match: re.Match[str]) -> str:
        prefix, key = match.group(1), match.group(2)
        if SECRET_QUERY_RE.search(key):
            return f"{prefix}{key}=[REDACTED]"
        return match.group(0)

    text = re.sub(r"([?&])([^=&#\s]+)=([^&#\s]*)", redact_query, text)
    text = SECRET_ASSIGN_RE.sub(r"\1\2[REDACTED]", text)
    return "".join(
        ch if (ch in "\n\t" or ord(ch) >= 0x20) else f"\\u{ord(ch):04x}"
        for ch in text
    )


def sanitize_value(value: Any) -> Any:
    if isinstance(value, Path):
        return sanitize_text(str(value))
    if isinstance(value, dict):
        result = {}
        for key, item in value.items():
            text_key = str(key)
            if text_key in ("author", "text") or SECRET_KEY_RE.search(text_key):
                result[text_key] = "[REDACTED]"
            else:
                result[text_key] = sanitize_value(item)
        return result
    if isinstance(value, (list, tuple)):
        return [sanitize_value(item) for item in value]
    if isinstance(value, set):
        return [sanitize_value(item) for item in sorted(value, key=str)]
    if isinstance(value, str):
        return sanitize_text(value)
    if isinstance(value, float):
        return value if math.isfinite(value) else None
    if value is None or isinstance(value, (bool, int)):
        return value
    return sanitize_text(value)


def atomic_write_json(path: Path, payload: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    clean = sanitize_value(payload)
    encoded = (
        json.dumps(clean, indent=2, sort_keys=True, ensure_ascii=False, allow_nan=False)
        + "\n"
    )
    temp = path.with_name(f".{path.name}.tmp.{os.getpid()}")
    with open(temp, "w", encoding="utf-8") as handle:
        handle.write(encoded)
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temp, path)


def atomic_write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_name(f".{path.name}.tmp.{os.getpid()}")
    with open(temp, "w", encoding="utf-8") as handle:
        handle.write(text)
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(temp, path)


def finite_number(value: Any) -> float | None:
    if value is None or isinstance(value, bool):
        return None
    try:
        number = float(value)
    except (TypeError, ValueError):
        return None
    return number if math.isfinite(number) else None


def int_or_none(value: Any) -> int | None:
    if value is None or isinstance(value, bool):
        return None
    try:
        number = int(value)
    except (TypeError, ValueError):
        return None
    return number


def round_or_none(value: float | None, digits: int = 3) -> float | None:
    if value is None or not math.isfinite(value):
        return None
    return round(value, digits)


def percentile(values: Iterable[float], q: float) -> float | None:
    ordered = sorted(
        float(v) for v in values if v is not None and math.isfinite(float(v))
    )
    if not ordered:
        return None
    rank = max(1, math.ceil(q * len(ordered)))
    return ordered[min(rank - 1, len(ordered) - 1)]


def latency_summary(values: Iterable[float]) -> dict:
    clean = [float(v) for v in values if v is not None and math.isfinite(float(v))]
    if not clean:
        return {
            "count": 0,
            "min_ms": None,
            "median_ms": None,
            "p50_ms": None,
            "p95_ms": None,
            "max_ms": None,
        }
    return {
        "count": len(clean),
        "min_ms": round(min(clean), 3),
        "median_ms": round(statistics.median(clean), 3),
        "p50_ms": round(percentile(clean, 0.50), 3),
        "p95_ms": round(percentile(clean, 0.95), 3),
        "max_ms": round(max(clean), 3),
    }


def scenario_slug(scenario: str) -> str:
    return scenario.replace(":", "-")


# ---------------------------------------------------------------------------
# Expected schedule


def all_scenarios() -> tuple[str, ...]:
    return tuple(
        f"{implementation}:{sequence}:{lifecycle}"
        for implementation in IMPLEMENTATIONS
        for sequence in SEQUENCES
        for lifecycle in LIFECYCLES
    )


def expected_schedule() -> list[dict]:
    tasks: list[dict] = []
    for scenario in all_scenarios():
        implementation, sequence, lifecycle = scenario.split(":")
        for index in range(1, NOISE_PAIRS + 1):
            block_name = f"aa-{index:02d}"
            for slot, suffix in enumerate(("first", "second")):
                tasks.append(
                    {
                        "scenario": scenario,
                        "implementation": implementation,
                        "sequence": sequence,
                        "lifecycle": lifecycle,
                        "block_kind": "aa",
                        "block_index": index,
                        "block_name": block_name,
                        "order": ["A", "A"],
                        "slot": slot,
                        "arm": "A",
                        "label": f"{block_name}-{suffix}-A",
                    }
                )
        for index in range(1, ABC_BLOCKS + 1):
            block_name = f"abc-{index:02d}"
            order = list(PERMUTATIONS[(index - 1) % len(PERMUTATIONS)])
            for slot, arm in enumerate(order):
                tasks.append(
                    {
                        "scenario": scenario,
                        "implementation": implementation,
                        "sequence": sequence,
                        "lifecycle": lifecycle,
                        "block_kind": "abc",
                        "block_index": index,
                        "block_name": block_name,
                        "order": order,
                        "slot": slot,
                        "arm": arm,
                        "label": f"{block_name}-slot{slot + 1}-{arm}",
                    }
                )
    return tasks


# ---------------------------------------------------------------------------
# Sample compaction and metrics


def compact_sample(sample: dict) -> dict:
    if not isinstance(sample, dict):
        sample = {}
    wall_time = sample.get("wall_time")
    missing_processes = sample.get("missing_processes")
    if isinstance(missing_processes, list):
        missing_count = len(missing_processes)
    else:
        missing_count = int_or_none(missing_processes)
    complete = sample.get("complete")
    label = sample.get("label")
    return {
        "label": sanitize_text(label) if label is not None else None,
        "elapsed_seconds": finite_number(sample.get("elapsed_seconds")),
        "wall_time": sanitize_text(wall_time) if wall_time is not None else None,
        "pss_mib": finite_number(sample.get("pss_mib")),
        "swap_pss_mib": finite_number(sample.get("swap_pss_mib")),
        "processes": int_or_none(sample.get("processes")),
        "renderer_processes": int_or_none(sample.get("renderer_processes")),
        "vanished": int_or_none(sample.get("vanished")),
        "complete": complete if isinstance(complete, bool) else None,
        "missing_processes": missing_count,
        "memory_available_mib": finite_number(sample.get("memory_available_mib")),
        "memory_total_mib": finite_number(sample.get("memory_total_mib")),
        "swap_used_mib": finite_number(sample.get("swap_used_mib")),
        "cpu_seconds": finite_number(sample.get("cpu_seconds")),
        "sample_overhead_ms": finite_number(sample.get("sample_overhead_ms")),
    }


def fixed_5s_integral(
    samples: list[dict],
    *,
    interval: float = 1.0,
    window: float = FIXED_WINDOW_SECONDS,
) -> dict:
    """Integrate PSS over [0, window] using 1 Hz steady samples.

    The value at t=window is linearly interpolated between the bracketing
    samples when there is no sample exactly at the boundary.  If coverage does
    not reach the boundary, a gap larger than 1.5*interval occurs in the window,
    the first sample starts too late, or an incomplete/missing-PSS sample falls
    in the window, the metric is marked missing rather than extrapolated.
    """
    interval = finite_number(interval) or 1.0
    if interval <= 0:
        interval = 1.0
    start_tolerance = interval * 0.25
    timed = []
    for sample in samples:
        if not isinstance(sample, dict):
            continue
        elapsed = finite_number(sample.get("elapsed_seconds"))
        if elapsed is None:
            continue
        timed.append((elapsed, sample))
    timed.sort(key=lambda item: item[0])

    missing = lambda reason: {
        "status": "missing",
        "value_mib_seconds": None,
        "reason": reason,
        "end_interpolated": None,
        "first_sample_seconds": round_or_none(timed[0][0]) if timed else None,
        "last_sample_seconds": round_or_none(timed[-1][0]) if timed else None,
    }

    if not timed:
        return missing("no_steady_samples")
    if timed[0][0] < -1e-6:
        return missing("negative_sample_time")
    if timed[0][0] > start_tolerance:
        return missing("first_sample_after_window_start")

    if not any(t <= window + 1e-9 for t, _ in timed):
        return missing("no_samples_in_fixed_window")

    # Locate the bracketing samples for the fixed-window end.
    exact_end = next(
        ((t, s) for t, s in timed if abs(t - window) <= 1e-9), None
    )
    if exact_end is not None:
        left = exact_end
        right = exact_end
        end_sample = exact_end[1]
    else:
        left_candidates = [(t, s) for t, s in timed if t < window]
        right_candidates = [(t, s) for t, s in timed if t > window]
        if not left_candidates:
            return missing("no_sample_at_or_before_window_end")
        if not right_candidates:
            return missing("coverage_ends_before_fixed_window")
        left = left_candidates[-1]
        right = right_candidates[0]
        end_sample = None

    # Validate samples in and bracketing the window.
    relevant = [
        (t, s)
        for t, s in timed
        if (-1e-9 <= t <= window + 1e-9)
        or t == right[0]
        or t == left[0]
    ]
    for t, sample in relevant:
        if sample.get("complete") is False:
            return missing("incomplete_sample_in_fixed_window")
        if finite_number(sample.get("pss_mib")) is None:
            return missing("missing_pss_in_fixed_window")

    valid = [
        (t, float(sample["pss_mib"]))
        for t, sample in timed
        if finite_number(sample.get("pss_mib")) is not None
    ]
    if len(valid) < 2:
        return missing("insufficient_samples")

    # Gap checks across actual samples in [0, window] and the end bracket.
    span = [(t, s) for t, s in timed if 0 <= t <= window + 1e-9]
    if not exact_end:
        span.append(right)
    span.sort(key=lambda item: item[0])
    for (t1, _), (t2, _) in zip(span, span[1:]):
        if t2 - t1 > interval * 1.5:
            return missing(
                f"gap_in_fixed_window:{round(t1, 3)}-{round(t2, 3)}"
            )
    # Check the gap from the last actual sample in-window to the window end.
    last_before = max((t for t, _ in timed if t <= window + 1e-9), default=None)
    if last_before is not None and window - last_before > interval * 1.5:
        return missing("gap_before_fixed_window_end")

    if exact_end is not None:
        end_value = float(exact_end[1]["pss_mib"])
        end_interpolated = False
        right_time = window
    else:
        left_t, left_sample = left
        right_t, right_sample = right
        if right_t - left_t > interval * 1.5:
            return missing("gap_before_fixed_window_end")
        left_value = float(left_sample["pss_mib"])
        right_value = float(right_sample["pss_mib"])
        if right_t == left_t:
            end_value = left_value
        else:
            fraction = (window - left_t) / (right_t - left_t)
            end_value = left_value + (right_value - left_value) * fraction
        end_interpolated = True
        right_time = right_t

    points = [(t, value) for t, value in valid if 0 <= t <= window + 1e-9]
    if exact_end is not None:
        # Keep a single exact endpoint point.
        points = [(t, value) for t, value in points if abs(t - window) > 1e-9]
        points.append((window, end_value))
    else:
        points = [(t, value) for t, value in points if t < window]
        points.append((window, end_value))
    points.sort(key=lambda item: item[0])
    if points and points[0][0] > 0:
        # Tiny startup offset within tolerance: hold first value to t=0.
        points.insert(0, (0.0, points[0][1]))
    if len(points) < 2:
        return missing("insufficient_samples")
    area = 0.0
    for (t1, v1), (t2, v2) in zip(points, points[1:]):
        dt_seconds = t2 - t1
        if dt_seconds > 0:
            area += (v1 + v2) / 2.0 * dt_seconds
    return {
        "status": "ok",
        "value_mib_seconds": round(area, 3),
        "reason": None,
        "end_interpolated": end_interpolated,
        "first_sample_seconds": round_or_none(timed[0][0]),
        "last_sample_seconds": round_or_none(timed[-1][0]),
    }


def _stats_min_median_max(values: list[float]) -> dict:
    if not values:
        return {"min": None, "max": None, "median": None, "peak": None}
    return {
        "min": round(min(values), 3),
        "max": round(max(values), 3),
        "median": round(statistics.median(values), 3),
        "peak": round(max(values), 3),
    }


def summarize_samples(
    compact_samples: list[dict],
    *,
    interval: float,
    raw_samples: list[dict] | None = None,
) -> dict:
    interval = finite_number(interval) or 1.0
    if interval <= 0:
        interval = 1.0
    steady = [
        sample
        for sample in compact_samples
        if sample.get("label") in (None, "steady")
    ]
    timed = sorted(
        (
            sample
            for sample in steady
            if sample.get("elapsed_seconds") is not None
        ),
        key=lambda sample: sample["elapsed_seconds"],
    )
    valid_pss = [
        sample for sample in timed if sample.get("pss_mib") is not None
    ]
    if not timed:
        duration = 0.0
        gaps: list[dict] = []
        missing_count = 0
        expected = 0
    else:
        duration = max(0.0, timed[-1]["elapsed_seconds"] - timed[0]["elapsed_seconds"])
        gaps = []
        missing_count = 0
        for first, second in zip(timed, timed[1:]):
            delta = second["elapsed_seconds"] - first["elapsed_seconds"]
            if delta > interval * 1.5:
                missed = max(1, int(round(delta / interval)) - 1)
                missing_count += missed
                gaps.append(
                    {
                        "from_seconds": round(first["elapsed_seconds"], 3),
                        "to_seconds": round(second["elapsed_seconds"], 3),
                        "gap_seconds": round(delta, 3),
                        "estimated_missing": missed,
                    }
                )
        expected = max(1, int(duration / interval) + 1) if duration > 0 else len(timed)
        missing_count = max(missing_count, max(0, expected - len(timed)))

    integrated_pss = 0.0
    integrated_swap = 0.0
    for first, second in zip(valid_pss, valid_pss[1:]):
        dt_seconds = second["elapsed_seconds"] - first["elapsed_seconds"]
        integrated_pss += (first["pss_mib"] + second["pss_mib"]) / 2.0 * dt_seconds
        swap_first = first.get("swap_pss_mib") or 0.0
        swap_second = second.get("swap_pss_mib") or 0.0
        integrated_swap += (swap_first + swap_second) / 2.0 * dt_seconds

    pss_values = [float(s["pss_mib"]) for s in valid_pss]
    swap_values = [
        float(s["swap_pss_mib"])
        for s in valid_pss
        if s.get("swap_pss_mib") is not None
    ]
    process_values = [
        int(s["processes"]) for s in timed if s.get("processes") is not None
    ]
    renderer_values = [
        int(s["renderer_processes"])
        for s in timed
        if s.get("renderer_processes") is not None
    ]
    available_values = [
        float(s["memory_available_mib"])
        for s in timed
        if s.get("memory_available_mib") is not None
    ]
    swap_used_values = [
        float(s["swap_used_mib"])
        for s in timed
        if s.get("swap_used_mib") is not None
    ]
    overhead_values = [
        float(s["sample_overhead_ms"])
        for s in timed
        if s.get("sample_overhead_ms") is not None
    ]
    cpu_first = timed[0].get("cpu_seconds") if timed else None
    cpu_last = timed[-1].get("cpu_seconds") if timed else None
    cpu_delta = (
        round(float(cpu_last) - float(cpu_first), 6)
        if cpu_first is not None and cpu_last is not None
        else None
    )
    fixed = fixed_5s_integral(steady, interval=interval)

    metrics = {
        "sample_interval_seconds": interval,
        "duration_seconds": round(duration, 3),
        "sample_count": len(timed),
        "steady_sample_count": len(timed),
        "complete_samples": sum(1 for s in timed if s.get("complete") is True),
        "incomplete_samples": sum(1 for s in timed if s.get("complete") is False),
        "expected_samples": expected,
        "missing_samples": missing_count,
        "gaps": gaps,
        "integrated_pss_mib_seconds": round(integrated_pss, 3) if valid_pss else None,
        "fixed_5s_integrated_pss_mib_seconds": fixed["value_mib_seconds"],
        "fixed_5s_status": fixed["status"],
        "fixed_5s_reason": fixed["reason"],
        "fixed_5s_end_interpolated": fixed["end_interpolated"],
        "steady_median_pss_mib": round(statistics.median(pss_values), 3)
        if pss_values
        else None,
        "peak_pss_mib": round(max(pss_values), 3) if pss_values else None,
        "min_pss_mib": round(min(pss_values), 3) if pss_values else None,
        "process_count": _stats_min_median_max(process_values),
        "renderer_process_count": _stats_min_median_max(renderer_values),
        "integrated_swap_mib_seconds": round(integrated_swap, 3)
        if valid_pss
        else None,
        "median_swap_pss_mib": round(statistics.median(swap_values), 3)
        if swap_values
        else None,
        "peak_swap_pss_mib": round(max(swap_values), 3) if swap_values else None,
        "memory_available": {
            "min_mib": round(min(available_values), 3) if available_values else None,
            "median_mib": round(statistics.median(available_values), 3)
            if available_values
            else None,
            "swap_used_median_mib": round(statistics.median(swap_used_values), 3)
            if swap_used_values
            else None,
        },
        "cpu_seconds": cpu_delta,
        "cpu_core_fraction": (
            round(cpu_delta / duration, 6)
            if cpu_delta is not None and duration > 0
            else None
        ),
        "sample_overhead_ms": {
            "mean": round(statistics.mean(overhead_values), 4)
            if overhead_values
            else None,
            "max": round(max(overhead_values), 4) if overhead_values else None,
            "total": round(sum(overhead_values), 4) if overhead_values else None,
        },
    }
    return metrics


def summarize_latency(raw: dict, task: dict) -> dict:
    attempts = raw.get("attempts")
    if not isinstance(attempts, list):
        attempts = []
    attempts = [a for a in attempts if isinstance(a, dict)]
    completion_values = [
        float(v)
        for a in attempts
        if (v := finite_number(a.get("task_completion_ms"))) is not None
    ]
    completion = latency_summary(completion_values)
    first_completion = (
        finite_number(attempts[0].get("task_completion_ms")) if attempts else None
    )
    completion["cold_ms"] = round_or_none(first_completion)
    warm_values = [
        float(v)
        for a in attempts[1:]
        if (v := finite_number(a.get("task_completion_ms"))) is not None
    ]
    completion["warm_median_ms"] = (
        round(statistics.median(warm_values), 3) if warm_values else None
    )
    completion["warm_p95_ms"] = (
        round(percentile(warm_values, 0.95), 3) if warm_values else None
    )

    switch_values: list[float] = []
    for attempt in attempts:
        for action in attempt.get("actions", []) or []:
            if not isinstance(action, dict):
                continue
            if action.get("kind") in ("open", "handoff"):
                continue
            if action.get("action") in ("a", "b"):
                value = finite_number(action.get("input_to_correct_view_ms"))
                if value is not None:
                    switch_values.append(value)
        for switch in attempt.get("switches", []) or []:
            if not isinstance(switch, dict):
                continue
            if switch.get("action") in ("a", "b"):
                value = finite_number(switch.get("input_to_correct_view_ms"))
                if value is not None:
                    switch_values.append(value)
    channel_switch = latency_summary(switch_values)
    return {"completion": completion, "channel_switch": channel_switch}


def summarize_coverage(raw: dict, task: dict) -> dict:
    attempts = raw.get("attempts")
    if not isinstance(attempts, list):
        attempts = []
    attempts = [a for a in attempts if isinstance(a, dict)]
    completed = sum(1 for attempt in attempts if attempt.get("ok"))
    failed = sum(1 for attempt in attempts if not attempt.get("ok"))
    handoffs = sum(1 for attempt in attempts if attempt.get("handoff") is not None)
    arm_role = task.get("arm")
    failure_reasons: set[str] = set()
    for attempt in attempts:
        errors = attempt.get("errors")
        if isinstance(errors, list):
            for error in errors:
                text = sanitize_text(error)
                failure_reasons.add(text.split(":", 1)[0])
    l0_seconds = (
        sum(
            float(finite_number(a.get("handoff_open_ms")) or 0.0) for a in attempts
        )
        / 1000.0
    )
    handoff_seconds = (
        sum(float(finite_number(a.get("handoff_ms")) or 0.0) for a in attempts) / 1000.0
    )
    return {
        "attempts": len(attempts),
        "completed_attempts": completed,
        "failed_attempts": failed,
        "handoffs": handoffs,
        "completed_l3_tasks": completed if arm_role in ("B", "C") else 0,
        "completed_l0_tasks": completed if arm_role == "A" else 0,
        "unsupported_handoff_tasks": handoffs,
        "failure_reasons": sorted(failure_reasons),
        "time_at_l0_seconds": round(l0_seconds, 3),
        "handoff_time_seconds": round(handoff_seconds, 3),
    }


def compact_build(arm: dict) -> dict:
    build = arm.get("build") if isinstance(arm.get("build"), dict) else {}
    config = arm.get("config") if isinstance(arm.get("config"), dict) else {}

    def obj(name: str) -> dict:
        value = build.get(name)
        return value if isinstance(value, dict) else {}

    chromium = obj("chromium")
    view = obj("view")
    fixture = obj("fixture")
    index = obj("index")
    verify = obj("verify")
    hashes = {
        "config_digest": arm.get("config_digest")
        if isinstance(arm.get("config_digest"), str)
        else None,
        "backgrounds_digest": config.get("backgrounds_digest")
        if isinstance(config.get("backgrounds_digest"), str)
        else None,
        "chromium_sha256": chromium.get("sha256")
        if isinstance(chromium.get("sha256"), str)
        else None,
        "fixture_sha256": fixture.get("sha256")
        if isinstance(fixture.get("sha256"), str)
        else None,
        "index_sha256": index.get("sha256")
        if isinstance(index.get("sha256"), str)
        else None,
        "verify_sha256": verify.get("sha256")
        if isinstance(verify.get("sha256"), str)
        else None,
        "view_sha256": view.get("sha256")
        if isinstance(view.get("sha256"), str)
        else None,
    }
    metadata = {
        "chromium_exists": chromium.get("exists")
        if isinstance(chromium.get("exists"), bool)
        else None,
        "chromium_size_bytes": int_or_none(chromium.get("size_bytes")),
        "chromium_version_expected": chromium.get("version_expected")
        if isinstance(chromium.get("version_expected"), str)
        else None,
        "view_exists": view.get("exists")
        if isinstance(view.get("exists"), bool)
        else None,
        "view_size_bytes": int_or_none(view.get("size_bytes")),
        "cpu_model": build.get("cpu_model") if isinstance(build.get("cpu_model"), str) else None,
        "platform": build.get("platform") if isinstance(build.get("platform"), str) else None,
        "machine": build.get("machine") if isinstance(build.get("machine"), str) else None,
        "python": build.get("python") if isinstance(build.get("python"), str) else None,
        "playwright": build.get("playwright")
        if isinstance(build.get("playwright"), str)
        else None,
        "psutil": build.get("psutil") if isinstance(build.get("psutil"), str) else None,
        "host_memory_mib": int_or_none(build.get("host_memory_mib")),
        "display": build.get("display") if isinstance(build.get("display"), str) else None,
    }
    return {
        "hashes": sanitize_value(hashes),
        "metadata": sanitize_value(metadata),
    }


def compact_b2(summary: dict) -> dict:
    b2 = summary.get("b2") if isinstance(summary.get("b2"), dict) else {}
    keys = (
        "verified",
        "eligible_clean_only",
        "pressure_planned",
        "pressure_applied",
        "pressure_verified",
        "setup_release_required",
        "setup_release_ok",
    )
    result = {key: b2.get(key) for key in keys if key in b2}
    if "violations" in b2:
        result["violations"] = sanitize_value(b2.get("violations") or [])
    return result


def compact_instrumentation(summary: dict) -> dict:
    inst = summary.get("instrumentation")
    if not isinstance(inst, dict):
        return {}
    paint = inst.get("paint") if isinstance(inst.get("paint"), dict) else {}
    site = (
        inst.get("site_script_execution")
        if isinstance(inst.get("site_script_execution"), dict)
        else {}
    )
    renderer = (
        inst.get("renderer_residency")
        if isinstance(inst.get("renderer_residency"), dict)
        else {}
    )
    return sanitize_value(
        {
            "paint_status": paint.get("status"),
            "paint_reason": paint.get("reason"),
            "site_script_status": site.get("status"),
            "renderer_residency_status": renderer.get("status"),
        }
    )


def compact_energy(summary: dict, raw: dict) -> dict:
    metrics = summary.get("metrics") if isinstance(summary.get("metrics"), dict) else {}
    energy = metrics.get("energy") if isinstance(metrics.get("energy"), dict) else None
    if energy is not None:
        return sanitize_value(
            {
                "status": energy.get("status", "unknown"),
                "joules": finite_number(energy.get("joules")),
                "reason": energy.get("reason"),
            }
        )
    raw_samples = raw.get("samples") if isinstance(raw.get("samples"), list) else []
    known = [
        s
        for s in raw_samples
        if isinstance(s, dict)
        and s.get("energy_status") == "known"
        and finite_number(s.get("energy_total_j")) is not None
    ]
    reasons = sorted(
        {
            sanitize_text(s.get("energy_reason"))
            for s in raw_samples
            if isinstance(s, dict) and s.get("energy_reason")
        }
    )
    if raw_samples and len(known) == len(raw_samples):
        return {
            "status": "known",
            "joules": round(
                max(
                    0.0,
                    float(known[-1]["energy_total_j"])
                    - float(known[0]["energy_total_j"]),
                ),
                9,
            ),
            "reason": None,
        }
    return {
        "status": "unknown",
        "joules": None,
        "reason": "; ".join(reasons) or "not provided",
    }


def compact_swap_io(summary: dict, raw: dict) -> dict:
    metrics = summary.get("metrics") if isinstance(summary.get("metrics"), dict) else {}
    swap_io = metrics.get("swap_io") if isinstance(metrics.get("swap_io"), dict) else None
    if swap_io is not None:
        return sanitize_value(swap_io)
    raw_samples = raw.get("samples") if isinstance(raw.get("samples"), list) else []
    vm = [
        s.get("vmstat")
        for s in raw_samples
        if isinstance(s, dict) and isinstance(s.get("vmstat"), dict)
    ]
    if len(vm) < 2:
        return {}
    result = {}
    for key in ("pswpin", "pswpout", "pgmajfault"):
        first = finite_number(vm[0].get(key))
        last = finite_number(vm[-1].get(key))
        if first is not None and last is not None:
            result[f"{key}_delta"] = int(last - first)
    return result


def compact_arm(
    arm: dict,
    source_rel: str,
    *,
    input_config: dict | None = None,
) -> tuple[dict, dict]:
    task = arm.get("task") if isinstance(arm.get("task"), dict) else {}
    summary = arm.get("summary") if isinstance(arm.get("summary"), dict) else {}
    raw = arm.get("raw") if isinstance(arm.get("raw"), dict) else {}
    arm_config = arm.get("config") if isinstance(arm.get("config"), dict) else {}
    merged_config = input_config if isinstance(input_config, dict) else arm_config
    interval = finite_number(arm_config.get("sample_interval"))
    if interval is None:
        interval = finite_number(merged_config.get("sample_interval"))
    if interval is None or interval <= 0:
        interval = 1.0
    raw_samples = raw.get("samples") if isinstance(raw.get("samples"), list) else []
    compact_samples = [
        compact_sample(sample) for sample in raw_samples if isinstance(sample, dict)
    ]
    compact_samples.sort(
        key=lambda sample: (
            sample.get("elapsed_seconds") is None,
            sample.get("elapsed_seconds")
            if sample.get("elapsed_seconds") is not None
            else 0.0,
        )
    )
    metrics = summarize_samples(
        compact_samples, interval=interval, raw_samples=raw_samples
    )
    metrics["energy"] = compact_energy(summary, raw)
    metrics["swap_io"] = compact_swap_io(summary, raw)

    latency = summarize_latency(raw, task)
    coverage = summarize_coverage(raw, task)
    build = compact_build(arm)
    scenario = task.get("scenario") if isinstance(task.get("scenario"), str) else "unknown"
    label = task.get("label") if isinstance(task.get("label"), str) else "unknown"
    parity = summary.get("parity") if isinstance(summary.get("parity"), dict) else {}
    diagnostic = arm_config.get("diagnostic")
    if diagnostic is None:
        diagnostic = summary.get("diagnostic")
    slug = scenario_slug(scenario)
    samples_file = f"samples/{slug}/{label}.json"
    arm_file = f"arms/{slug}/{label}.json"
    record = {
        "schema": "ozma.w6.matched.compact.arm.v1",
        "task": sanitize_value(task),
        "scenario": sanitize_text(scenario),
        "label": sanitize_text(label),
        "source_checkpoint": sanitize_text(source_rel),
        "file": arm_file,
        "samples_file": samples_file,
        "ok": bool(arm.get("ok")),
        "diagnostic": bool(diagnostic) if diagnostic is not None else None,
        "config_digest": build["hashes"].get("config_digest"),
        "started_at": sanitize_text(arm.get("started_at"))
        if arm.get("started_at") is not None
        else None,
        "finished_at": sanitize_text(arm.get("finished_at"))
        if arm.get("finished_at") is not None
        else None,
        "failures": sanitize_value(arm.get("failures") or []),
        "parity": {
            "passed": parity.get("passed")
            if isinstance(parity.get("passed"), bool)
            else None,
            "failures": sanitize_value(parity.get("failures") or []),
        },
        "b2": compact_b2(summary),
        "instrumentation": compact_instrumentation(summary),
        "metrics": sanitize_value(metrics),
        "latency": sanitize_value(latency),
        "coverage": sanitize_value(coverage),
        "build": build["metadata"],
        "build_hashes": build["hashes"],
        "sample_count": len(compact_samples),
    }
    samples_payload = {
        "schema": SAMPLES_SCHEMA,
        "scenario": sanitize_text(scenario),
        "label": sanitize_text(label),
        "sample_interval_seconds": interval,
        "samples": compact_samples,
    }
    return record, samples_payload


# ---------------------------------------------------------------------------
# Directory compaction


def _task_matches(expected: dict, actual: dict) -> dict:
    fields = (
        "scenario",
        "implementation",
        "sequence",
        "lifecycle",
        "block_kind",
        "block_index",
        "block_name",
        "order",
        "slot",
        "arm",
        "label",
    )
    mismatches = {}
    for field in fields:
        expected_value = expected.get(field)
        actual_value = actual.get(field)
        if actual_value != expected_value:
            mismatches[field] = {
                "expected": sanitize_value(expected_value),
                "actual": sanitize_value(actual_value),
            }
    return mismatches


def _bundle(record: dict | None) -> dict | None:
    if not record:
        return None
    metrics = record.get("metrics") or {}
    latency = record.get("latency") or {}
    return {
        "integrated_pss_mib_seconds": metrics.get("integrated_pss_mib_seconds"),
        "fixed_5s_integrated_pss_mib_seconds": metrics.get(
            "fixed_5s_integrated_pss_mib_seconds"
        ),
        "steady_median_pss_mib": metrics.get("steady_median_pss_mib"),
        "channel_switch_p95_ms": (latency.get("channel_switch") or {}).get("p95_ms"),
        "completion_median_ms": (latency.get("completion") or {}).get("median_ms"),
    }


def compute_noise(scenario: str, records: dict[str, dict]) -> dict:
    pairs = []
    max_abs: dict[str, float | None] = {key: None for key in METRIC_KEYS}
    counts: dict[str, int] = {key: 0 for key in METRIC_KEYS}
    complete_pairs = 0
    for index in range(1, NOISE_PAIRS + 1):
        block_name = f"aa-{index:02d}"
        first_label = f"{block_name}-first-A"
        second_label = f"{block_name}-second-A"
        first_record = records.get(first_label)
        second_record = records.get(second_label)
        first_bundle = _bundle(first_record)
        second_bundle = _bundle(second_record)
        present = first_record is not None and second_record is not None
        if present:
            complete_pairs += 1
        deltas = {}
        abs_deltas = {}
        for metric in METRIC_KEYS:
            first_value = first_bundle.get(metric) if first_bundle else None
            second_value = second_bundle.get(metric) if second_bundle else None
            if first_value is None or second_value is None:
                deltas[metric] = None
                abs_deltas[metric] = None
                continue
            delta = float(second_value) - float(first_value)
            deltas[metric] = round(delta, 3)
            abs_delta = abs(delta)
            abs_deltas[metric] = round(abs_delta, 3)
            counts[metric] += 1
            current = max_abs[metric]
            max_abs[metric] = (
                round(abs_delta, 3)
                if current is None
                else round(max(current, abs_delta), 3)
            )
        pairs.append(
            {
                "block": index,
                "block_name": block_name,
                "labels": [first_label, second_label],
                "present": present,
                "first": first_bundle,
                "second": second_bundle,
                "delta_second_minus_first": deltas,
                "abs_delta": abs_deltas,
            }
        )
    return {
        "scenario": scenario,
        "pairs": pairs,
        "max_abs_delta": max_abs,
        "metric_pair_counts": counts,
        "complete_pairs": complete_pairs,
        "complete": complete_pairs == NOISE_PAIRS
        and all(count == NOISE_PAIRS for count in counts.values()),
    }


def compute_paired(
    scenario: str, records: dict[str, dict], noise: dict
) -> dict:
    blocks = []
    noise_bounds = noise.get("max_abs_delta", {})
    complete_blocks = 0
    for index in range(1, ABC_BLOCKS + 1):
        block_name = f"abc-{index:02d}"
        order = list(PERMUTATIONS[(index - 1) % len(PERMUTATIONS)])
        labels = {
            role: f"{block_name}-slot{slot + 1}-{role}"
            for slot, role in enumerate(order)
        }
        present_roles = [
            role for role in order if labels[role] in records
        ]
        complete = all(labels[role] in records for role in ARM_ROLES)
        if complete:
            complete_blocks += 1
        metrics = {
            role: _bundle(records.get(labels[role])) for role in ARM_ROLES
        }
        paired: dict[str, dict] = {}
        base_bundle = metrics.get("A")
        for role in ("B", "C"):
            role_bundle = metrics.get(role)
            if base_bundle is None or role_bundle is None:
                paired[role] = {
                    "status": "missing_arm",
                    "delta_A_minus_role": {metric: None for metric in METRIC_KEYS},
                    "noise_bound": {metric: noise_bounds.get(metric) for metric in METRIC_KEYS},
                    "delta_minus_noise": {metric: None for metric in METRIC_KEYS},
                    "exceeds_noise_bound": {metric: None for metric in METRIC_KEYS},
                }
                continue
            deltas = {}
            delta_minus_noise = {}
            exceeds = {}
            for metric in METRIC_KEYS:
                a_value = base_bundle.get(metric)
                role_value = role_bundle.get(metric)
                bound = noise_bounds.get(metric)
                if a_value is None or role_value is None:
                    deltas[metric] = None
                    delta_minus_noise[metric] = None
                    exceeds[metric] = None
                    continue
                delta = float(a_value) - float(role_value)
                deltas[metric] = round(delta, 3)
                if bound is None:
                    delta_minus_noise[metric] = None
                    exceeds[metric] = None
                else:
                    delta_minus_noise[metric] = round(delta - float(bound), 3)
                    exceeds[metric] = bool(delta > float(bound))
            paired[role] = {
                "status": "ok",
                "delta_A_minus_role": deltas,
                "noise_bound": {metric: noise_bounds.get(metric) for metric in METRIC_KEYS},
                "delta_minus_noise": delta_minus_noise,
                "exceeds_noise_bound": exceeds,
            }
        blocks.append(
            {
                "block": index,
                "block_name": block_name,
                "order": order,
                "labels": labels,
                "present_roles": present_roles,
                "complete": complete,
                "metrics": metrics,
                "paired": paired,
            }
        )
    return {
        "scenario": scenario,
        "blocks": blocks,
        "complete_blocks": complete_blocks,
        "complete": complete_blocks == ABC_BLOCKS,
    }


def _paired_aggregate(blocks: list[dict], role: str) -> dict:
    metrics_out = {}
    for metric in METRIC_KEYS:
        values = []
        for block in blocks:
            paired = (block.get("paired") or {}).get(role) or {}
            if paired.get("status") != "ok":
                continue
            value = (paired.get("delta_A_minus_role") or {}).get(metric)
            if value is not None:
                values.append(float(value))
        if values:
            metrics_out[metric] = {
                "count": len(values),
                "mean": round(statistics.mean(values), 3),
                "median": round(statistics.median(values), 3),
                "min": round(min(values), 3),
                "max": round(max(values), 3),
            }
        else:
            metrics_out[metric] = {
                "count": 0,
                "mean": None,
                "median": None,
                "min": None,
                "max": None,
            }
    return metrics_out


def _collect_global_build(records: list[dict]) -> dict:
    fields = (
        "config_digest",
        "backgrounds_digest",
        "chromium_sha256",
        "fixture_sha256",
        "index_sha256",
        "verify_sha256",
        "view_sha256",
    )
    distinct: dict[str, list[str]] = {field: [] for field in fields}
    for record in records:
        hashes = record.get("build_hashes") or {}
        for field in fields:
            value = hashes.get(field)
            if isinstance(value, str) and value not in distinct[field]:
                distinct[field].append(value)
    hashes = {}
    mismatches = []
    for field in fields:
        values = distinct[field]
        hashes[field] = values[0] if len(values) == 1 else None
        if len(values) > 1:
            mismatches.append(field)
    metadata = {}
    if records:
        metadata = records[0].get("build") or {}
    return {
        "metadata": sanitize_value(metadata),
        "hashes": hashes,
        "distinct_hashes": distinct,
        "consistent": len(mismatches) == 0,
        "mismatches": mismatches,
    }


def _compact_config(input_config: dict | None, records: list[dict]) -> dict:
    config = input_config if isinstance(input_config, dict) else {}
    keys = (
        "arm_seconds",
        "background_tabs",
        "backgrounds_digest",
        "dataset",
        "diagnostic",
        "full_arm_seconds",
        "network_schedule",
        "oracle",
        "pressure_at_ratio",
        "pressure_every_seconds",
        "pressure_hold_seconds",
        "pressure_sequence",
        "profile_seed",
        "sample_interval",
        "switches_per_task",
        "task_interval",
        "view_startup_grace",
        "view_timeout",
        "viewport",
    )
    result = {key: sanitize_value(config.get(key)) for key in keys if key in config}
    if "_digest" in config:
        result["config_digest"] = config.get("_digest")
    if not result and records:
        first = records[0]
        result = {
            "diagnostic": first.get("diagnostic"),
            "config_digest": first.get("config_digest"),
        }
    return result


def _config_mismatches(arm_config: dict, input_config: dict | None) -> list[str]:
    if not isinstance(input_config, dict) or not isinstance(arm_config, dict):
        return []
    mismatches = []
    for key, value in arm_config.items():
        if key.startswith("_") or key in ("backgrounds", "build"):
            continue
        if key in input_config and input_config[key] != value:
            mismatches.append(key)
    return sorted(mismatches)


def compact_directory(input_dir: Path, output_dir: Path) -> dict:
    input_dir = Path(input_dir)
    output_dir = Path(output_dir)
    if not input_dir.is_dir():
        raise FileNotFoundError(f"input directory not found: {input_dir}")
    output_dir.mkdir(parents=True, exist_ok=True)

    warnings: list[str] = []
    parse_errors: list[dict] = []
    input_config: dict | None = None
    config_path = input_dir / "config.json"
    if config_path.is_file():
        try:
            loaded = json.loads(config_path.read_text(encoding="utf-8"))
            if isinstance(loaded, dict):
                input_config = loaded
            else:
                warnings.append("input config.json is not an object")
        except (OSError, json.JSONDecodeError) as exc:
            warnings.append(f"could not read config.json: {type(exc).__name__}")
    else:
        warnings.append("input config.json not present")

    expected_tasks = expected_schedule()
    expected_by_key = {
        (task["scenario"], task["label"]): task for task in expected_tasks
    }
    expected_by_scenario: dict[str, list[dict]] = {s: [] for s in all_scenarios()}
    for task in expected_tasks:
        expected_by_scenario[task["scenario"]].append(task)

    arms_dir = input_dir / "arms"
    arm_files = sorted(arms_dir.rglob("*.json")) if arms_dir.is_dir() else []
    if not arm_files:
        warnings.append("no raw arm checkpoints found under arms/")

    records_by_key: dict[tuple[str, str], dict] = {}
    duplicate_keys: dict[tuple[str, str], list[str]] = {}
    unexpected_files: list[dict] = []
    arm_config_mismatches: dict[tuple[str, str], list[str]] = {}

    for path in arm_files:
        source_rel = path.relative_to(input_dir).as_posix()
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            parse_errors.append(
                {
                    "file": sanitize_text(source_rel),
                    "error": type(exc).__name__,
                }
            )
            continue
        if not isinstance(data, dict):
            parse_errors.append(
                {"file": sanitize_text(source_rel), "error": "not_json_object"}
            )
            continue
        task = data.get("task") if isinstance(data.get("task"), dict) else {}
        scenario = task.get("scenario")
        label = task.get("label")
        if not isinstance(scenario, str) or not isinstance(label, str):
            unexpected_files.append(
                {
                    "file": sanitize_text(source_rel),
                    "reason": "missing_task_scenario_or_label",
                }
            )
            continue
        record, samples_payload = compact_arm(
            data, source_rel, input_config=input_config
        )
        key = (scenario, label)
        if key in records_by_key:
            duplicate_keys.setdefault(key, [records_by_key[key]["source_checkpoint"]]).append(
                sanitize_text(source_rel)
            )
            warnings.append(
                f"duplicate arm checkpoint for {scenario}/{label}: {sanitize_text(source_rel)}"
            )
            continue
        arm_config = data.get("config") if isinstance(data.get("config"), dict) else {}
        mismatches = _config_mismatches(arm_config, input_config)
        if mismatches:
            arm_config_mismatches[key] = mismatches
            warnings.append(
                f"config mismatch for {scenario}/{label}: {', '.join(mismatches)}"
            )
        if scenario not in expected_by_scenario or (scenario, label) not in expected_by_key:
            unexpected_files.append(
                {
                    "file": sanitize_text(source_rel),
                    "scenario": sanitize_text(scenario),
                    "label": sanitize_text(label),
                    "reason": "unexpected_scenario_or_label",
                }
            )
        # Preserve the raw checkpoint's relative path under arms/ in output,
        # with the compact sample series mirrored under samples/.
        arm_output_rel = source_rel
        if arm_output_rel.startswith("arms/") and arm_output_rel.endswith(".json"):
            samples_output_rel = "samples/" + arm_output_rel[len("arms/"):]
        else:
            safe_scenario = re.sub(
                r"[^A-Za-z0-9._-]+", "_", scenario_slug(scenario)
            ) or "unknown"
            safe_label = re.sub(r"[^A-Za-z0-9._-]+", "_", label) or "unknown"
            arm_output_rel = f"arms/{safe_scenario}/{safe_label}.json"
            samples_output_rel = f"samples/{safe_scenario}/{safe_label}.json"
        record["file"] = sanitize_text(arm_output_rel)
        record["samples_file"] = sanitize_text(samples_output_rel)
        records_by_key[key] = record
        atomic_write_json(output_dir / arm_output_rel, record)
        atomic_write_json(output_dir / samples_output_rel, samples_payload)

    # Input config digest consistency.
    input_digest = (
        input_config.get("_digest")
        if isinstance(input_config, dict)
        and isinstance(input_config.get("_digest"), str)
        else None
    )
    global_build = _collect_global_build(list(records_by_key.values()))
    if not global_build["consistent"]:
        warnings.append(
            "inconsistent build/config hashes across arms: "
            + ", ".join(global_build["mismatches"])
        )
    if input_digest is not None and global_build["distinct_hashes"]["config_digest"]:
        if global_build["distinct_hashes"]["config_digest"] != [input_digest]:
            warnings.append("arm config_digest does not match input config.json _digest")

    # Per-scenario schedule verification.
    schedule_scenarios: dict[str, dict] = {}
    total_expected = len(expected_tasks)
    total_present_expected = 0
    for scenario in all_scenarios():
        expected_rows = expected_by_scenario[scenario]
        expected_labels = [row["label"] for row in expected_rows]
        expected_label_set = set(expected_labels)
        present_labels = sorted(
            label
            for (scen, label) in records_by_key
            if scen == scenario and label in expected_label_set
        )
        unexpected_labels = sorted(
            label
            for (scen, label) in records_by_key
            if scen == scenario and label not in expected_label_set
        )
        missing_labels = [
            label
            for label in expected_labels
            if (scenario, label) not in records_by_key
        ]
        duplicates = [
            {"label": label, "files": files}
            for (scen, label), files in sorted(duplicate_keys.items())
            if scen == scenario
        ]
        metadata_mismatches = []
        config_digest_mismatches = []
        config_value_mismatches = []
        for label in present_labels:
            record = records_by_key[(scenario, label)]
            actual_task = record.get("task") or {}
            expected_task = expected_by_key[(scenario, label)]
            mismatches = _task_matches(expected_task, actual_task)
            expected_source = (
                f"arms/{scenario_slug(scenario)}/"
                f"{expected_task['block_name']}-slot{expected_task['slot'] + 1}-"
                f"{expected_task['arm']}.json"
            )
            source = record.get("source_checkpoint")
            if source != expected_source:
                mismatches["source_checkpoint"] = {
                    "expected": expected_source,
                    "actual": source,
                }
            if mismatches:
                metadata_mismatches.append({"label": label, "fields": mismatches})
            if input_digest is not None and record.get("config_digest") != input_digest:
                config_digest_mismatches.append(
                    {
                        "label": label,
                        "expected": input_digest,
                        "actual": record.get("config_digest"),
                    }
                )
            if (scenario, label) in arm_config_mismatches:
                config_value_mismatches.append(
                    {
                        "label": label,
                        "fields": arm_config_mismatches[(scenario, label)],
                    }
                )
        total_present_expected += len(present_labels)
        aa_pairs = []
        for index in range(1, NOISE_PAIRS + 1):
            block_name = f"aa-{index:02d}"
            pair_labels = [
                f"{block_name}-first-A",
                f"{block_name}-second-A",
            ]
            present = [
                label
                for label in pair_labels
                if (scenario, label) in records_by_key
            ]
            missing = [
                label
                for label in pair_labels
                if (scenario, label) not in records_by_key
            ]
            aa_pairs.append(
                {
                    "block": index,
                    "block_name": block_name,
                    "order": ["A", "A"],
                    "labels": pair_labels,
                    "present": len(present) == 2,
                    "present_labels": present,
                    "missing_labels": missing,
                }
            )
        abc_blocks = []
        for index in range(1, ABC_BLOCKS + 1):
            block_name = f"abc-{index:02d}"
            order = list(PERMUTATIONS[(index - 1) % len(PERMUTATIONS)])
            labels = {
                role: f"{block_name}-slot{slot + 1}-{role}"
                for slot, role in enumerate(order)
            }
            present_roles = [
                role for role in order if (scenario, labels[role]) in records_by_key
            ]
            missing_roles = [
                role for role in order if (scenario, labels[role]) not in records_by_key
            ]
            abc_blocks.append(
                {
                    "block": index,
                    "block_name": block_name,
                    "order": order,
                    "labels": labels,
                    "present_roles": present_roles,
                    "missing_roles": missing_roles,
                    "complete": len(missing_roles) == 0,
                }
            )
        metadata_ok = not (
            metadata_mismatches or unexpected_labels or duplicates
        )
        config_ok = not (config_digest_mismatches or config_value_mismatches)
        complete = len(missing_labels) == 0 and len(present_labels) == len(expected_labels)
        schedule_scenarios[scenario] = {
            "scenario": scenario,
            "expected_arms": len(expected_labels),
            "expected_aa_arms": 2 * NOISE_PAIRS,
            "expected_abc_arms": 3 * ABC_BLOCKS,
            "present_arms": len(present_labels),
            "present_aa_arms": sum(
                1 for label in present_labels if label.startswith("aa-")
            ),
            "present_abc_arms": sum(
                1 for label in present_labels if label.startswith("abc-")
            ),
            "complete": complete,
            "metadata_ok": metadata_ok,
            "config_ok": config_ok,
            "verified": complete and metadata_ok and config_ok,
            "missing_labels": missing_labels,
            "unexpected_labels": unexpected_labels,
            "duplicate_labels": duplicates,
            "metadata_mismatches": metadata_mismatches,
            "config_digest_mismatches": config_digest_mismatches,
            "config_value_mismatches": config_value_mismatches,
            "aa_pairs": aa_pairs,
            "abc_blocks": abc_blocks,
        }

    schedule_global = {
        "expected_scenarios": list(all_scenarios()),
        "expected_arms_per_scenario": 2 * NOISE_PAIRS + 3 * ABC_BLOCKS,
        "expected_total_arms": total_expected,
        "present_expected_arms": total_present_expected,
        "present_arms_total": len(records_by_key),
        "unexpected_files": unexpected_files,
        "parse_errors": parse_errors,
        "all_expected_present": all(
            row["complete"] for row in schedule_scenarios.values()
        ),
        "schedules_verified": all(
            row["verified"] for row in schedule_scenarios.values()
        ),
        "scenarios": schedule_scenarios,
    }

    # Scenario metrics: covered all expected scenarios, even absent ones.
    scenarios_out: dict[str, dict] = {}
    coverage_all_arms: dict[str, dict] = {}
    arms_index: dict[str, dict] = {}
    for scenario in all_scenarios():
        scenario_records = {
            label: record
            for (scen, label), record in records_by_key.items()
            if scen == scenario
        }
        noise = compute_noise(scenario, scenario_records)
        paired = compute_paired(scenario, scenario_records, noise)
        paired["aggregate"] = {
            role: _paired_aggregate(paired["blocks"], role)
            for role in ("B", "C")
        }
        schedule_row = schedule_scenarios[scenario]
        coverage_entries = {}
        coverage_summary = {
            "present_arms": 0,
            "missing_arms": 0,
            "failed_arms": 0,
            "attempts": 0,
            "completed_attempts": 0,
            "failed_attempts": 0,
            "handoffs": 0,
            "completed_l3_tasks": 0,
            "completed_l0_tasks": 0,
            "unsupported_handoff_tasks": 0,
            "time_at_l0_seconds": 0.0,
            "handoff_time_seconds": 0.0,
        }
        for task in expected_by_scenario[scenario]:
            label = task["label"]
            record = scenario_records.get(label)
            if record is None:
                coverage_entries[label] = {
                    "status": "missing",
                    "arm": task["arm"],
                    "block_kind": task["block_kind"],
                    "block_index": task["block_index"],
                    "slot": task["slot"],
                    "ok": None,
                    "coverage": None,
                }
                coverage_summary["missing_arms"] += 1
                continue
            coverage = record.get("coverage") or {}
            coverage_entries[label] = {
                "status": "present",
                "arm": task["arm"],
                "block_kind": task["block_kind"],
                "block_index": task["block_index"],
                "slot": task["slot"],
                "ok": record.get("ok"),
                "diagnostic": record.get("diagnostic"),
                "parity_passed": (record.get("parity") or {}).get("passed"),
                "coverage": coverage,
            }
            coverage_summary["present_arms"] += 1
            if not record.get("ok"):
                coverage_summary["failed_arms"] += 1
            for key in (
                "attempts",
                "completed_attempts",
                "failed_attempts",
                "handoffs",
                "completed_l3_tasks",
                "completed_l0_tasks",
                "unsupported_handoff_tasks",
            ):
                coverage_summary[key] += int(coverage.get(key) or 0)
            for key in ("time_at_l0_seconds", "handoff_time_seconds"):
                coverage_summary[key] += float(coverage.get(key) or 0.0)
        for key in ("time_at_l0_seconds", "handoff_time_seconds"):
            coverage_summary[key] = round(coverage_summary[key], 3)
        coverage_all_arms[scenario] = coverage_entries
        scenarios_out[scenario] = {
            "scenario": scenario,
            "schedule": {
                "complete": schedule_row["complete"],
                "metadata_ok": schedule_row["metadata_ok"],
                "config_ok": schedule_row["config_ok"],
                "verified": schedule_row["verified"],
                "present_arms": schedule_row["present_arms"],
                "expected_arms": schedule_row["expected_arms"],
                "missing_arm_count": len(schedule_row["missing_labels"]),
                "unexpected_labels": schedule_row["unexpected_labels"],
            },
            "noise": noise,
            "paired": paired,
            "coverage_summary": coverage_summary,
        }
        for label, record in scenario_records.items():
            arms_index[f"{scenario}/{label}"] = {
                "scenario": scenario,
                "label": label,
                "arm": (record.get("task") or {}).get("arm"),
                "block_kind": (record.get("task") or {}).get("block_kind"),
                "block_index": (record.get("task") or {}).get("block_index"),
                "slot": (record.get("task") or {}).get("slot"),
                "ok": record.get("ok"),
                "diagnostic": record.get("diagnostic"),
                "file": record.get("file"),
                "samples_file": record.get("samples_file"),
                "sample_count": record.get("sample_count"),
                "metrics": record.get("metrics"),
                "latency": record.get("latency"),
                "coverage": record.get("coverage"),
                "build_hashes": record.get("build_hashes"),
            }

    limitations = [
        "Descriptive compaction only: no claims, decisions, or statistical verdicts are made.",
        "Partial/filtered inputs are reported as missing expected arms/blocks/pairs; no arms, samples, or metrics are fabricated or extrapolated.",
        "Fixed 5 s integrated PSS integrates steady 1 Hz samples over t=0..5 with linear interpolation at t=5; a tiny startup offset (<=0.25*sample_interval) is held flat to t=0, and it is marked missing if coverage ends before 5 s, starts too late, has a gap >1.5*sample_interval, or includes incomplete/missing-PSS samples in the window.",
        "Raw integrated PSS and steady median PSS use the available recorded steady 1 Hz samples over the arm's recorded span; missing/gapped/incomplete samples can bias them and are reported in sample quality fields.",
        "Fixed 5 s PSS describes only the first 5 seconds of an arm and is not a substitute for whole-arm integrated PSS on long runs.",
        "Channel-switch p95 uses nearest-rank percentile over provider-observed input-to-correct-view switch records, matching the runner; typed-view B/C arms have no pixel paint provider, so paint metrics/energy may be unknown rather than inferred.",
        "Completion medians use task_completion_ms from raw attempts; coverage is recomputed from raw attempts (present arms have per-arm coverage; missing expected arms have null coverage placeholders in coverage_all_arms).",
        "Build/config hashes are copied or summarized from raw arm metadata/config (the compactor does not re-hash binaries); inconsistencies are flagged but compacted outputs are still emitted for inspection.",
        "Samples retain compact sanitized timing/counters/PSS/memory availability fields only; wall times and string reasons pass through a sanitizer, and raw action/snapshot payloads are intentionally omitted.",
        "Diagnostic or short runs are not full-protocol evidence; energy/GPU/paint availability limitations recorded by the runner remain as reported.",
    ]

    summary = {
        "schema": SCHEMA,
        "generated_at": utc_now(),
        "input": {
            "name": sanitize_text(input_dir.name),
            "arm_files_found": len(arm_files),
            "arms_loaded": len(records_by_key),
            "config_present": input_config is not None,
        },
        "claims": {
            "enabled": False,
            "note": "No claims are made; this output is descriptive compaction only.",
        },
        "config": _compact_config(input_config, list(records_by_key.values())),
        "build": global_build,
        "schedule": schedule_global,
        "scenarios": scenarios_out,
        "coverage_all_arms": coverage_all_arms,
        "arms": arms_index,
        "warnings": warnings,
        "limitations": limitations,
    }
    atomic_write_json(output_dir / "summary.json", summary)
    markdown = render_markdown(summary)
    atomic_write_text(output_dir / "summary.md", sanitize_text(markdown))
    return summary


# ---------------------------------------------------------------------------
# Markdown rendering


def _md(value: Any) -> str:
    if value is None:
        return "—"
    if isinstance(value, bool):
        return "yes" if value else "no"
    if isinstance(value, float):
        return f"{value:.3f}".rstrip("0").rstrip(".")
    return sanitize_text(value).replace("|", "\\|").replace("\n", " ")


def _delta_md(value: Any) -> str:
    if value is None:
        return "—"
    number = float(value)
    return f"{number:+.3f}" if number else "0"


def render_markdown(summary: dict) -> str:
    build = summary.get("build", {})
    hashes = build.get("hashes", {})
    config = summary.get("config", {})
    schedule = summary.get("schedule", {})
    scenarios = summary.get("scenarios", {})
    lines: list[str] = []
    lines.append("# W6 matched diagnostic compaction")
    lines.append("")
    lines.append(f"- Input: `{_md(summary.get('input', {}).get('name'))}`")
    lines.append(
        f"- Arms loaded: {summary.get('input', {}).get('arms_loaded', 0)} / "
        f"expected {schedule.get('expected_total_arms', 0)}"
    )
    lines.append(
        f"- Config: diagnostic={_md(config.get('diagnostic'))}, "
        f"arm_seconds={_md(config.get('arm_seconds'))}, "
        f"sample_interval={_md(config.get('sample_interval'))}, "
        f"config_digest={_md(config.get('config_digest') or hashes.get('config_digest'))}"
    )
    lines.append(
        "- Build hashes: "
        f"chromium={_md(hashes.get('chromium_sha256'))}, "
        f"fixture={_md(hashes.get('fixture_sha256'))}, "
        f"index={_md(hashes.get('index_sha256'))}, "
        f"verify={_md(hashes.get('verify_sha256'))}, "
        f"view={_md(hashes.get('view_sha256'))}, "
        f"backgrounds={_md(hashes.get('backgrounds_digest'))}"
    )
    lines.append(
        f"- Build/config hashes consistent: {_md(build.get('consistent'))}"
        + (
            f" (mismatches: {', '.join(build.get('mismatches', []))})"
            if build.get("mismatches")
            else ""
        )
    )
    lines.append(
        f"- Schedule: {schedule.get('present_expected_arms', 0)}/"
        f"{schedule.get('expected_total_arms', 0)} expected arms present; "
        f"all expected present={_md(schedule.get('all_expected_present'))}; "
        f"all schedules verified={_md(schedule.get('schedules_verified'))}"
    )
    lines.append(
        "- **No claims**: descriptive compaction only; no claim/decision verdicts are emitted."
    )
    lines.append("")

    lines.append("## Schedule and coverage (all arms)")
    lines.append("")
    lines.append(
        "| Scenario | Arms | AA pairs | ABC blocks | Schedule | Att/Comp/Fail | Handoffs | L3/L0 | L0 s | Missing arms |"
    )
    lines.append("|---|---:|---:|---:|---|---:|---:|---:|---:|---:|")
    for scenario in all_scenarios():
        row = scenarios.get(scenario)
        if not row:
            continue
        sched = row.get("schedule", {})
        cov = row.get("coverage_summary", {})
        schedule_text = (
            "verified"
            if sched.get("verified")
            else (
                "metadata/config issue"
                if sched.get("present_arms")
                and not (sched.get("metadata_ok") and sched.get("config_ok"))
                else ("partial" if not sched.get("complete") else "complete")
            )
        )
        noise = row.get("noise", {})
        paired = row.get("paired", {})
        aa_complete = sum(1 for p in noise.get("pairs", []) if p.get("present"))
        abc_complete = sum(
            1 for b in paired.get("blocks", []) if b.get("complete")
        )
        lines.append(
            "| "
            + " | ".join(
                [
                    scenario,
                    f"{sched.get('present_arms', 0)}/{sched.get('expected_arms', 0)}",
                    f"{aa_complete}/{NOISE_PAIRS}",
                    f"{abc_complete}/{ABC_BLOCKS}",
                    schedule_text,
                    f"{cov.get('attempts', 0)}/{cov.get('completed_attempts', 0)}/{cov.get('failed_attempts', 0)}",
                    str(cov.get("handoffs", 0)),
                    f"{cov.get('completed_l3_tasks', 0)}/{cov.get('completed_l0_tasks', 0)}",
                    _md(cov.get("time_at_l0_seconds")),
                    str(sched.get("missing_arm_count", 0)),
                ]
            )
            + " |"
        )
    lines.append("")
    lines.append(
        "Per-arm coverage for all expected arms (including missing placeholders) is in "
        "`summary.json` under `coverage_all_arms` and in `arms/` compact arm files."
    )
    lines.append("")

    lines.append("## Matched A/A noise maxima (max |second − first|)")
    lines.append("")
    lines.append(
        "| Scenario | Pairs | "
        + " | ".join(METRIC_LABELS[key].replace("|", "\\|") for key in METRIC_KEYS)
        + " |"
    )
    lines.append("|---|---:|" + "---:|" * len(METRIC_KEYS))
    for scenario in all_scenarios():
        row = scenarios.get(scenario)
        if not row:
            continue
        noise = row.get("noise", {})
        maxima = noise.get("max_abs_delta", {})
        lines.append(
            "| "
            + " | ".join(
                [
                    scenario,
                    str(noise.get("complete_pairs", 0)),
                ]
                + [_md(maxima.get(key)) for key in METRIC_KEYS]
            )
            + " |"
        )
    lines.append("")

    lines.append("## Paired A − B/C descriptive deltas")
    lines.append("")
    lines.append(
        "Positive delta means the role had lower resource/latency than A. "
        "Per-block paired values, noise bounds, and missing markers are in "
        "`summary.json` under `scenarios.<scenario>.paired`."
    )
    lines.append("")
    lines.append(
        "| Scenario | Role | Blocks | "
        + " | ".join(
            f"mean Δ {METRIC_LABELS[key].replace('|', '\\|')}" for key in METRIC_KEYS
        )
        + " |"
    )
    lines.append("|---|---|---:|" + "---:|" * len(METRIC_KEYS))
    any_paired = False
    for scenario in all_scenarios():
        row = scenarios.get(scenario)
        if not row:
            continue
        paired = row.get("paired", {})
        for role in ("B", "C"):
            agg = (paired.get("aggregate") or {}).get(role) or {}
            counts = [agg.get(key, {}).get("count", 0) for key in METRIC_KEYS]
            blocks = max(counts) if counts else 0
            if not blocks:
                continue
            any_paired = True
            lines.append(
                "| "
                + " | ".join(
                    [scenario, role, str(blocks)]
                    + [
                        _delta_md(agg.get(key, {}).get("mean"))
                        for key in METRIC_KEYS
                    ]
                )
                + " |"
            )
    if not any_paired:
        lines.append(
            "| _none_ | — | 0 | "
            + " | ".join("—" for _ in METRIC_KEYS)
            + " |"
        )
    lines.append("")

    warnings = summary.get("warnings") or []
    lines.append("## Warnings")
    lines.append("")
    if warnings:
        for warning in warnings:
            lines.append(f"- {_md(warning)}")
    else:
        lines.append("- None.")
    lines.append("")
    lines.append("## Limitations")
    lines.append("")
    for item in summary.get("limitations") or []:
        lines.append(f"- {_md(item)}")
    lines.append("")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Compact and verify raw W6 matched diagnostic results."
    )
    parser.add_argument("input_dir", type=Path, help="raw results directory")
    parser.add_argument("output_dir", type=Path, help="compact output directory")
    args = parser.parse_args(argv)
    try:
        summary = compact_directory(args.input_dir, args.output_dir)
    except Exception as exc:  # noqa: BLE001
        print(f"compact.py: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 1
    print(
        f"compacted {summary['input']['arms_loaded']} arms "
        f"({summary['schedule']['present_expected_arms']}/"
        f"{summary['schedule']['expected_total_arms']} expected present) -> "
        f"{args.output_dir}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
