# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Twinkle Tray parity: multi-monitor DDC/CI brightness schedules, idle dimming, and offsets."""

from __future__ import annotations

from typing import Any, Mapping


def _hhmm_to_minutes(hhmm: str) -> int:
    parts = str(hhmm).strip().split(":")
    if len(parts) != 2:
        raise ValueError(f"invalid HH:MM time `{hhmm}`")
    hh, mm = int(parts[0]), int(parts[1])
    if not (0 <= hh <= 23 and 0 <= mm <= 59):
        raise ValueError(f"out-of-range time `{hhmm}`")
    return hh * 60 + mm


def resolve_scheduled_brightness(
    schedule: list[Mapping[str, Any]],
    current_hhmm: str,
    *,
    idle_seconds: float = 0.0,
    idle_timeout_sec: float = 0.0,
    idle_dim_percent: int = 20,
    monitor_offsets: Mapping[str, int] | None = None,
) -> dict[str, Any]:
    """Compute target DDC/CI brightness per monitor from time-of-day schedule and idle state."""
    if not schedule:
        base = 100
    else:
        now_min = _hhmm_to_minutes(current_hhmm)
        points = sorted(
            ((_hhmm_to_minutes(str(item["time"])), int(item["brightness"])) for item in schedule),
            key=lambda p: p[0],
        )
        base = points[-1][1]
        for t_min, level in points:
            if now_min >= t_min:
                base = level
            else:
                break

    idle_dimmed = bool(idle_timeout_sec > 0 and idle_seconds >= idle_timeout_sec)
    if idle_dimmed:
        base = min(base, max(0, min(100, int(idle_dim_percent))))

    base = max(0, min(100, base))
    per_monitor: dict[str, int] = {}
    for mon_id, offset in (monitor_offsets or {}).items():
        per_monitor[str(mon_id)] = max(0, min(100, base + int(offset)))

    return {
        "base_brightness": base,
        "idle_dimmed": idle_dimmed,
        "per_monitor": per_monitor,
    }
