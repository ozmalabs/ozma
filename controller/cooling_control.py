# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""CoolerControl parity: multi-sensor fan/pump curve evaluation with hysteresis & ramp limits."""

from __future__ import annotations

from typing import Any


def evaluate_fan_curve(
    points: list[tuple[float, float]],
    sensor_temps_c: list[float],
    *,
    prev_duty_pct: float | None = None,
    prev_temp_c: float | None = None,
    hysteresis_c: float = 2.0,
    max_step_up_pct: float = 100.0,
    max_step_down_pct: float = 100.0,
    zero_rpm_below_c: float | None = None,
    aggregation: str = "max",
) -> dict[str, Any]:
    """Evaluate a CoolerControl-style fan/pump curve across multiple thermal sensors."""
    if not points:
        raise ValueError("fan curve requires at least 1 (temp_c, duty_pct) point")
    if not sensor_temps_c:
        raise ValueError("at least 1 sensor temperature is required")

    agg = aggregation.strip().lower()
    if agg == "avg":
        temp = sum(sensor_temps_c) / len(sensor_temps_c)
    elif agg == "min":
        temp = min(sensor_temps_c)
    else:
        temp = max(sensor_temps_c)

    # Apply downward hysteresis so fans don't oscillate around threshold boundaries
    effective_temp = temp
    if prev_temp_c is not None and temp < prev_temp_c and (prev_temp_c - temp) < max(0.0, hysteresis_c):
        effective_temp = prev_temp_c

    if zero_rpm_below_c is not None and effective_temp < zero_rpm_below_c:
        target_duty = 0.0
    else:
        sorted_pts = sorted((float(t), max(0.0, min(100.0, float(d)))) for t, d in points)
        if effective_temp <= sorted_pts[0][0]:
            target_duty = sorted_pts[0][1]
        elif effective_temp >= sorted_pts[-1][0]:
            target_duty = sorted_pts[-1][1]
        else:
            target_duty = sorted_pts[-1][1]
            for (t0, d0), (t1, d1) in zip(sorted_pts, sorted_pts[1:]):
                if t0 <= effective_temp <= t1:
                    span = max(1e-6, t1 - t0)
                    frac = (effective_temp - t0) / span
                    target_duty = d0 + frac * (d1 - d0)
                    break

    if prev_duty_pct is not None:
        if target_duty > prev_duty_pct:
            target_duty = min(target_duty, prev_duty_pct + max(0.0, max_step_up_pct))
        elif target_duty < prev_duty_pct:
            target_duty = max(target_duty, prev_duty_pct - max(0.0, max_step_down_pct))

    return {
        "effective_temp_c": round(effective_temp, 2),
        "duty_pct": round(max(0.0, min(100.0, target_duty)), 2),
    }
