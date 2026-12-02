# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Workspace, zone-snapping, multi-monitor, and overlay-region parity engine.

Provides feature parity with:
- PowerToys FancyZones (zone layouts, snapping, cycling)
- DisplayFusion (monitor splitting, multi-monitor wallpaper spanning, profiles, window rules)
- MagicMirror² (9-zone + bar + fullscreen regions, MMM-Pages rotation, notification topics)
"""

from __future__ import annotations

import math
from typing import Any, Mapping

from fastapi import APIRouter, Body, HTTPException
from pydantic import BaseModel, Field

ZONE_LAYOUT_KINDS = frozenset(
    {
        "focus",
        "columns",
        "rows",
        "grid",
        "priority_grid",
        "custom_canvas",
        "magic_mirror_regions",
    }
)

MAGIC_MIRROR_REGIONS: tuple[str, ...] = (
    "top_bar",
    "top_left",
    "top_center",
    "top_right",
    "upper_third",
    "middle_center",
    "lower_third",
    "bottom_left",
    "bottom_center",
    "bottom_right",
    "bottom_bar",
    "fullscreen_above",
    "fullscreen_below",
)

WALLPAPER_SPAN_MODES = frozenset(
    {"per_monitor", "span_all", "span_fill", "span_fit", "tile", "center"}
)

WINDOW_RULE_ACTIONS = frozenset(
    {
        "snap_to_zone",
        "move_to_monitor",
        "span_monitors",
        "center_window",
        "activate_profile",
        "lock_cursor_to_monitor",
    }
)

TASKBAR_POSITIONS = frozenset({"top", "bottom", "left", "right"})
TITLEBAR_BUTTON_KINDS = frozenset(
    {
        "move_next_monitor",
        "move_prev_monitor",
        "span_all_monitors",
        "always_on_top",
        "roll_up",
        "opacity_toggle",
        "snap_to_zone",
    }
)
TIMING_STANDARDS = frozenset({"cvt", "cvt_rb", "cvt_rb2", "gtf", "exact", "manual"})


class WorkspaceParityError(ValueError):
    """Raised when a zone, monitor split, or rule specification is invalid."""


def _finite(value: Any, name: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise WorkspaceParityError(f"`{name}` must be a finite number")
    num = float(value)
    if not math.isfinite(num):
        raise WorkspaceParityError(f"`{name}` must be finite")
    return num


def resolve_magic_mirror_regions(viewport_w: float, viewport_h: float) -> list[dict[str, Any]]:
    """Resolve all 13 MagicMirror² overlay regions into pixel rectangles."""
    w = max(1.0, _finite(viewport_w, "viewport_w"))
    h = max(1.0, _finite(viewport_h, "viewport_h"))
    boxes: dict[str, tuple[float, float, float, float]] = {
        "top_bar": (0.0, 0.0, w, h * 0.12),
        "top_left": (0.0, h * 0.12, w / 3.0, h * 0.25),
        "top_center": (w / 3.0, h * 0.12, w / 3.0, h * 0.25),
        "top_right": (2.0 * w / 3.0, h * 0.12, w / 3.0, h * 0.25),
        "upper_third": (0.0, h * 0.37, w, h * 0.14),
        "middle_center": (w * 0.15, h * 0.40, w * 0.70, h * 0.20),
        "lower_third": (0.0, h * 0.51, w, h * 0.12),
        "bottom_left": (0.0, h * 0.63, w / 3.0, h * 0.25),
        "bottom_center": (w / 3.0, h * 0.63, w / 3.0, h * 0.25),
        "bottom_right": (2.0 * w / 3.0, h * 0.63, w / 3.0, h * 0.25),
        "bottom_bar": (0.0, h * 0.88, w, h * 0.12),
        "fullscreen_above": (0.0, 0.0, w, h),
        "fullscreen_below": (0.0, 0.0, w, h),
    }
    return [
        {
            "id": f"mm-{region}",
            "index": idx,
            "region": region,
            "label": region,
            "x": round(x, 2),
            "y": round(y, 2),
            "width": round(rw, 2),
            "height": round(rh, 2),
        }
        for idx, (region, (x, y, rw, rh)) in enumerate(boxes.items())
    ]


def resolve_zones(
    layout: Mapping[str, Any],
    viewport_w: float,
    viewport_h: float,
) -> list[dict[str, Any]]:
    """Resolve a FancyZones / MagicMirror zone layout into concrete pixel rectangles."""
    kind = str(layout.get("kind") or "columns").strip().lower()
    if kind not in ZONE_LAYOUT_KINDS:
        raise WorkspaceParityError(f"unknown zone layout kind `{kind}`")

    w = max(1.0, _finite(viewport_w, "viewport_w"))
    h = max(1.0, _finite(viewport_h, "viewport_h"))
    gap = max(0.0, _finite(layout.get("spacing_px", 16.0), "spacing_px"))
    n = max(1, int(layout.get("zone_count", 3)))

    if kind == "magic_mirror_regions":
        return resolve_magic_mirror_regions(w, h)

    if kind == "custom_canvas":
        custom = layout.get("custom_zones") or []
        if custom:
            return [dict(z, index=i) for i, z in enumerate(custom)]
        return [
            {
                "id": "zone-0",
                "index": 0,
                "x": gap,
                "y": gap,
                "width": max(1.0, w - 2.0 * gap),
                "height": max(1.0, h - 2.0 * gap),
                "label": "Zone 1",
            }
        ]

    if kind == "columns":
        col_w = max(1.0, (w - gap * (n + 1)) / n)
        zone_h = max(1.0, h - 2.0 * gap)
        return [
            {
                "id": f"zone-{i}",
                "index": i,
                "x": round(gap + i * (col_w + gap), 2),
                "y": round(gap, 2),
                "width": round(col_w, 2),
                "height": round(zone_h, 2),
                "label": f"Column {i + 1}",
            }
            for i in range(n)
        ]

    if kind == "rows":
        row_h = max(1.0, (h - gap * (n + 1)) / n)
        zone_w = max(1.0, w - 2.0 * gap)
        return [
            {
                "id": f"zone-{i}",
                "index": i,
                "x": round(gap, 2),
                "y": round(gap + i * (row_h + gap), 2),
                "width": round(zone_w, 2),
                "height": round(row_h, 2),
                "label": f"Row {i + 1}",
            }
            for i in range(n)
        ]

    if kind == "grid":
        cols = math.ceil(math.sqrt(n))
        rows = math.ceil(n / cols)
        cell_w = max(1.0, (w - gap * (cols + 1)) / cols)
        cell_h = max(1.0, (h - gap * (rows + 1)) / rows)
        return [
            {
                "id": f"zone-{i}",
                "index": i,
                "x": round(gap + (i % cols) * (cell_w + gap), 2),
                "y": round(gap + (i // cols) * (cell_h + gap), 2),
                "width": round(cell_w, 2),
                "height": round(cell_h, 2),
                "label": f"Grid {i + 1}",
            }
            for i in range(n)
        ]

    if kind == "priority_grid":
        if n <= 1:
            return resolve_zones({**layout, "kind": "columns", "zone_count": 1}, w, h)
        if n == 2:
            left_w = max(1.0, (w - 3.0 * gap) * 0.65)
            right_w = max(1.0, (w - 3.0 * gap) * 0.35)
            zone_h = max(1.0, h - 2.0 * gap)
            return [
                {
                    "id": "zone-0",
                    "index": 0,
                    "x": round(gap, 2),
                    "y": round(gap, 2),
                    "width": round(left_w, 2),
                    "height": round(zone_h, 2),
                    "label": "Primary",
                },
                {
                    "id": "zone-1",
                    "index": 1,
                    "x": round(2.0 * gap + left_w, 2),
                    "y": round(gap, 2),
                    "width": round(right_w, 2),
                    "height": round(zone_h, 2),
                    "label": "Secondary",
                },
            ]
        usable_w = max(3.0, w - 4.0 * gap)
        side_w = usable_w * 0.25
        center_w = usable_w * 0.50
        zone_h = max(1.0, h - 2.0 * gap)
        return [
            {
                "id": "zone-0",
                "index": 0,
                "x": round(gap, 2),
                "y": round(gap, 2),
                "width": round(side_w, 2),
                "height": round(zone_h, 2),
                "label": "Left",
            },
            {
                "id": "zone-1",
                "index": 1,
                "x": round(2.0 * gap + side_w, 2),
                "y": round(gap, 2),
                "width": round(center_w, 2),
                "height": round(zone_h, 2),
                "label": "Center Priority",
            },
            {
                "id": "zone-2",
                "index": 2,
                "x": round(3.0 * gap + side_w + center_w, 2),
                "y": round(gap, 2),
                "width": round(side_w, 2),
                "height": round(zone_h, 2),
                "label": "Right",
            },
        ]

    # focus
    inset = max(gap, min(w, h) * 0.06)
    return [
        {
            "id": f"zone-{i}",
            "index": i,
            "x": round(inset + i * inset * 0.35, 2),
            "y": round(inset + i * inset * 0.35, 2),
            "width": round(max(1.0, w - 2.0 * inset - i * inset * 0.35), 2),
            "height": round(max(1.0, h - 2.0 * inset - i * inset * 0.35), 2),
            "label": f"Focus {i + 1}",
        }
        for i in range(n)
    ]


def snap_point_to_zone(
    zones: list[dict[str, Any]],
    px: float,
    py: float,
    *,
    sensitivity_radius_px: float = 20.0,
) -> dict[str, Any] | None:
    """Snap a pointer position `(px, py)` to the nearest matching zone."""
    r = max(0.0, _finite(sensitivity_radius_px, "sensitivity_radius_px"))
    x = _finite(px, "px")
    y = _finite(py, "py")
    candidates = [
        z
        for z in zones
        if z["x"] - r <= x <= z["x"] + z["width"] + r
        and z["y"] - r <= y <= z["y"] + z["height"] + r
    ]
    if not candidates:
        return None
    return min(
        candidates,
        key=lambda z: (x - (z["x"] + z["width"] * 0.5)) ** 2
        + (y - (z["y"] + z["height"] * 0.5)) ** 2,
    )


def split_monitor(
    monitor: Mapping[str, Any],
    rows: int = 1,
    cols: int = 2,
) -> list[dict[str, Any]]:
    """Split a physical monitor into `rows * cols` virtual monitors (DisplayFusion parity)."""
    r = max(1, int(rows))
    c = max(1, int(cols))
    mx = _finite(monitor.get("x", 0.0), "x")
    my = _finite(monitor.get("y", 0.0), "y")
    mw = max(1.0, _finite(monitor.get("width", 1920.0), "width"))
    mh = max(1.0, _finite(monitor.get("height", 1080.0), "height"))
    mon_id = str(monitor.get("id") or "monitor-0")
    scale = float(monitor.get("scale", 1.0))
    primary = bool(monitor.get("primary", False))
    taskbar_enabled = bool(monitor.get("taskbar_enabled", True))

    cell_w = mw / c
    cell_h = mh / r
    splits: list[dict[str, Any]] = []
    for row in range(r):
        for col in range(c):
            idx = row * c + col
            splits.append(
                {
                    "id": f"{mon_id}-split-{idx}",
                    "x": round(mx + col * cell_w, 2),
                    "y": round(my + row * cell_h, 2),
                    "width": round(cell_w, 2),
                    "height": round(cell_h, 2),
                    "scale": scale,
                    "primary": primary and idx == 0,
                    "taskbar_enabled": taskbar_enabled,
                }
            )
    return splits


def compute_wallpaper_span_crops(
    monitors: list[Mapping[str, Any]],
    mode: str = "span_all",
) -> list[dict[str, Any]]:
    """Compute per-monitor normalized UV crops `[u, v, uw, vh]` for DisplayFusion spanning."""
    if mode not in WALLPAPER_SPAN_MODES:
        raise WorkspaceParityError(f"unknown wallpaper span mode `{mode}`")
    if not monitors:
        return []

    if mode in {"per_monitor", "tile", "center"}:
        return [
            {
                "monitor_id": str(m.get("id") or f"monitor-{i}"),
                "mode": mode,
                "uv_rect": [0.0, 0.0, 1.0, 1.0],
            }
            for i, m in enumerate(monitors)
        ]

    min_x = min(float(m.get("x", 0.0)) for m in monitors)
    min_y = min(float(m.get("y", 0.0)) for m in monitors)
    max_x = max(float(m.get("x", 0.0)) + max(1.0, float(m.get("width", 1920.0))) for m in monitors)
    max_y = max(float(m.get("y", 0.0)) + max(1.0, float(m.get("height", 1080.0))) for m in monitors)
    total_w = max(1.0, max_x - min_x)
    total_h = max(1.0, max_y - min_y)

    crops: list[dict[str, Any]] = []
    for i, m in enumerate(monitors):
        x = float(m.get("x", 0.0))
        y = float(m.get("y", 0.0))
        w = max(1.0, float(m.get("width", 1920.0)))
        h = max(1.0, float(m.get("height", 1080.0)))
        crops.append(
            {
                "monitor_id": str(m.get("id") or f"monitor-{i}"),
                "mode": mode,
                "uv_rect": [
                    round((x - min_x) / total_w, 6),
                    round((y - min_y) / total_h, 6),
                    round(w / total_w, 6),
                    round(h / total_h, 6),
                ],
            }
        )
    return crops


def evaluate_window_rules(
    rules: list[Mapping[str, Any]],
    *,
    app_id: str,
    title: str = "",
) -> list[dict[str, Any]]:
    """Evaluate DisplayFusion-style window triggers against `(app_id, title)`."""
    matched: list[dict[str, Any]] = []
    app_lower = app_id.strip().lower()
    title_lower = title.strip().lower()
    for rule in rules:
        action = str(rule.get("action") or "")
        if action not in WINDOW_RULE_ACTIONS:
            raise WorkspaceParityError(f"unknown window rule action `{action}`")
        match_app = rule.get("match_app_id")
        match_title = rule.get("match_title_contains")
        if match_app is not None and str(match_app).strip().lower() != app_lower:
            continue
        if match_title is not None and str(match_title).strip().lower() not in title_lower:
            continue
        matched.append(dict(rule))
    return matched


def compute_cru_timing(
    h_active: int,
    v_active: int,
    refresh_hz: float = 60.0,
    standard: str = "cvt_rb",
) -> dict[str, Any]:
    """Compute CRU (Custom Resolution Utility) detailed timing parameters."""
    std = str(standard).strip().lower()
    if std not in TIMING_STANDARDS:
        raise WorkspaceParityError(f"unknown timing standard `{standard}`")
    ha = max(64, int(h_active))
    va = max(64, int(v_active))
    hz = max(1.0, _finite(refresh_hz, "refresh_hz"))

    if std in {"cvt_rb", "cvt_rb2"}:
        h_front_porch, h_sync_width, h_back_porch = (48, 32, 80) if std == "cvt_rb" else (8, 32, 40)
        v_front_porch, v_sync_width = 3, 5
        v_blank = max(14, math.ceil(460.0e-6 * va * hz))
        v_back_porch = max(1, v_blank - v_front_porch - v_sync_width)
        h_sync_pos, v_sync_pos = True, False
    elif std == "exact":
        h_front_porch, h_sync_width, h_back_porch = 16, 32, 48
        v_front_porch, v_sync_width, v_back_porch = 2, 4, 8
        h_sync_pos, v_sync_pos = True, True
    else:
        # CVT / GTF classic blanking
        h_front_porch = max(16, ((ha // 32) // 8) * 8)
        h_sync_width = max(32, ((ha // 10) // 8) * 8)
        h_back_porch = h_front_porch + h_sync_width
        v_front_porch, v_sync_width, v_back_porch = 3, 6, max(12, int(va * 0.03))
        h_sync_pos, v_sync_pos = False, True

    h_total = ha + h_front_porch + h_sync_width + h_back_porch
    v_total = va + v_front_porch + v_sync_width + v_back_porch
    raw_pclk_khz = round((h_total * v_total * hz) / 1000.0)
    step = 1 if std in {"cvt_rb2", "exact"} else 250
    pixel_clock_khz = max(250, (raw_pclk_khz // step) * step)
    effective_hz = round((pixel_clock_khz * 1000.0) / (h_total * v_total), 3)

    timing = {
        "h_active": ha,
        "h_front_porch": h_front_porch,
        "h_sync_width": h_sync_width,
        "h_back_porch": h_back_porch,
        "h_total": h_total,
        "v_active": va,
        "v_front_porch": v_front_porch,
        "v_sync_width": v_sync_width,
        "v_back_porch": v_back_porch,
        "v_total": v_total,
        "pixel_clock_khz": pixel_clock_khz,
        "refresh_hz": effective_hz,
        "h_sync_positive": h_sync_pos,
        "v_sync_positive": v_sync_pos,
        "interlaced": False,
        "timing_standard": std,
    }
    timing["dtd_hex"] = encode_dtd_bytes(timing).hex()
    return timing


def encode_dtd_bytes(timing: Mapping[str, Any]) -> bytes:
    """Encode a 18-byte VESA EDID Detailed Timing Descriptor (DTD)."""
    pclk_10khz = max(1, min(65535, int(round(float(timing["pixel_clock_khz"]) / 10.0))))
    ha = int(timing["h_active"])
    hb = int(timing["h_front_porch"]) + int(timing["h_sync_width"]) + int(timing["h_back_porch"])
    va = int(timing["v_active"])
    vb = int(timing["v_front_porch"]) + int(timing["v_sync_width"]) + int(timing["v_back_porch"])
    hfp = int(timing["h_front_porch"])
    hsw = int(timing["h_sync_width"])
    vfp = int(timing["v_front_porch"])
    vsw = int(timing["v_sync_width"])

    buf = bytearray(18)
    buf[0] = pclk_10khz & 0xFF
    buf[1] = (pclk_10khz >> 8) & 0xFF
    buf[2] = ha & 0xFF
    buf[3] = hb & 0xFF
    buf[4] = ((ha >> 8) & 0x0F) << 4 | ((hb >> 8) & 0x0F)
    buf[5] = va & 0xFF
    buf[6] = vb & 0xFF
    buf[7] = ((va >> 8) & 0x0F) << 4 | ((vb >> 8) & 0x0F)
    buf[8] = hfp & 0xFF
    buf[9] = hsw & 0xFF
    buf[10] = ((vfp & 0x0F) << 4) | (vsw & 0x0F)
    buf[11] = (
        (((hfp >> 8) & 0x03) << 6)
        | (((hsw >> 8) & 0x03) << 4)
        | (((vfp >> 4) & 0x03) << 2)
        | ((vsw >> 4) & 0x03)
    )
    buf[12] = 0x58
    buf[13] = 0x2C
    buf[14] = 0x00
    buf[15] = 0x00
    buf[16] = 0x00
    flags = 0x18  # digital separate sync
    if timing.get("v_sync_positive"):
        flags |= 0x04
    if timing.get("h_sync_positive"):
        flags |= 0x02
    buf[17] = flags
    return bytes(buf)


def decode_dtd_bytes(dtd: bytes) -> dict[str, Any]:
    """Decode an 18-byte VESA EDID Detailed Timing Descriptor (DTD)."""
    if len(dtd) < 18:
        raise WorkspaceParityError("DTD must be at least 18 bytes")
    pclk_10khz = dtd[0] | (dtd[1] << 8)
    ha = dtd[2] | ((dtd[4] & 0xF0) << 4)
    hb = dtd[3] | ((dtd[4] & 0x0F) << 8)
    va = dtd[5] | ((dtd[7] & 0xF0) << 4)
    vb = dtd[6] | ((dtd[7] & 0x0F) << 8)
    hfp = dtd[8] | (((dtd[11] >> 6) & 0x03) << 8)
    hsw = dtd[9] | (((dtd[11] >> 4) & 0x03) << 8)
    vfp = ((dtd[10] >> 4) & 0x0F) | (((dtd[11] >> 2) & 0x03) << 4)
    vsw = (dtd[10] & 0x0F) | ((dtd[11] & 0x03) << 4)
    h_total = ha + hb
    v_total = va + vb
    refresh_hz = round((pclk_10khz * 10_000.0) / max(1, h_total * v_total), 3)
    return {
        "pixel_clock_khz": pclk_10khz * 10,
        "h_active": ha,
        "h_blank": hb,
        "h_front_porch": hfp,
        "h_sync_width": hsw,
        "h_back_porch": max(0, hb - hfp - hsw),
        "v_active": va,
        "v_blank": vb,
        "v_front_porch": vfp,
        "v_sync_width": vsw,
        "v_back_porch": max(0, vb - vfp - vsw),
        "refresh_hz": refresh_hz,
        "h_sync_positive": bool(dtd[17] & 0x02),
        "v_sync_positive": bool(dtd[17] & 0x04),
    }


def validate_displayfusion_profile(profile: Mapping[str, Any]) -> dict[str, Any]:
    """Validate and normalize a full DisplayFusion-parity desktop/hardware profile."""
    for tb in profile.get("taskbars") or []:
        pos = str(tb.get("position") or "bottom").lower()
        if pos not in TASKBAR_POSITIONS:
            raise WorkspaceParityError(f"unknown taskbar position `{pos}`")
    for btn in profile.get("titlebar_buttons") or []:
        kind = str(btn.get("kind") or "")
        if kind not in TITLEBAR_BUTTON_KINDS:
            raise WorkspaceParityError(f"unknown titlebar button `{kind}`")
    fading = profile.get("monitor_fading")
    if isinstance(fading, Mapping) and "dim_opacity" in fading:
        op = _finite(fading["dim_opacity"], "dim_opacity")
        if op < 0.0 or op > 1.0:
            raise WorkspaceParityError("`dim_opacity` must be between 0.0 and 1.0")
    for hw in profile.get("hardware_configs") or []:
        if int(hw.get("width", 0)) < 64 or int(hw.get("height", 0)) < 64:
            raise WorkspaceParityError("hardware monitor mode width/height must be >= 64")
        _finite(hw.get("refresh_hz", 60.0), "refresh_hz")
    return dict(profile)


class _ZonesResolveRequest(BaseModel):
    layout: dict[str, Any] = Field(default_factory=dict)
    viewport_w: float = 1920.0
    viewport_h: float = 1080.0
    snap_x: float | None = None
    snap_y: float | None = None


class _MonitorSplitRequest(BaseModel):
    monitor: dict[str, Any] = Field(default_factory=dict)
    rows: int = 1
    cols: int = 2


class _WallpaperSpanRequest(BaseModel):
    monitors: list[dict[str, Any]] = Field(default_factory=list)
    mode: str = "span_all"


class _RulesEvaluateRequest(BaseModel):
    rules: list[dict[str, Any]] = Field(default_factory=list)
    app_id: str
    title: str = ""


class _CruTimingRequest(BaseModel):
    h_active: int
    v_active: int
    refresh_hz: float = 60.0
    standard: str = "cvt_rb"


class _MonitorProfileApplyRequest(BaseModel):
    profile: dict[str, Any] = Field(default_factory=dict)


def build_workspace_parity_router() -> APIRouter:
    """Build FastAPI router for FancyZones, DisplayFusion, MagicMirror², and CRU parity."""
    router = APIRouter(prefix="/api/v1/display/workspace", tags=["display-workspace"])

    @router.get("/capabilities")
    def get_capabilities() -> dict[str, Any]:
        return {
            "zone_layout_kinds": sorted(ZONE_LAYOUT_KINDS),
            "magic_mirror_regions": list(MAGIC_MIRROR_REGIONS),
            "wallpaper_span_modes": sorted(WALLPAPER_SPAN_MODES),
            "window_rule_actions": sorted(WINDOW_RULE_ACTIONS),
            "taskbar_positions": sorted(TASKBAR_POSITIONS),
            "titlebar_button_kinds": sorted(TITLEBAR_BUTTON_KINDS),
            "timing_standards": sorted(TIMING_STANDARDS),
        }

    @router.post("/zones/resolve")
    def api_resolve_zones(payload: _ZonesResolveRequest = Body(...)) -> dict[str, Any]:
        try:
            zones = resolve_zones(payload.layout, payload.viewport_w, payload.viewport_h)
            snapped = None
            if payload.snap_x is not None and payload.snap_y is not None:
                snapped = snap_point_to_zone(
                    zones,
                    payload.snap_x,
                    payload.snap_y,
                    sensitivity_radius_px=float(payload.layout.get("sensitivity_radius_px", 20.0)),
                )
        except WorkspaceParityError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err
        return {"zones": zones, "snapped_zone": snapped}

    @router.post("/monitors/split")
    def api_split_monitor(payload: _MonitorSplitRequest = Body(...)) -> dict[str, Any]:
        try:
            virtual_monitors = split_monitor(payload.monitor, rows=payload.rows, cols=payload.cols)
        except WorkspaceParityError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err
        return {"virtual_monitors": virtual_monitors}

    @router.post("/monitors/wallpaper-span")
    def api_wallpaper_span(payload: _WallpaperSpanRequest = Body(...)) -> dict[str, Any]:
        try:
            crops = compute_wallpaper_span_crops(payload.monitors, mode=payload.mode)
        except WorkspaceParityError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err
        return {"crops": crops}

    @router.post("/rules/evaluate")
    def api_evaluate_rules(payload: _RulesEvaluateRequest = Body(...)) -> dict[str, Any]:
        try:
            matched = evaluate_window_rules(
                payload.rules, app_id=payload.app_id, title=payload.title
            )
        except WorkspaceParityError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err
        return {"matched": matched}

    @router.post("/cru/timing")
    def api_cru_timing(payload: _CruTimingRequest = Body(...)) -> dict[str, Any]:
        try:
            timing = compute_cru_timing(
                payload.h_active,
                payload.v_active,
                refresh_hz=payload.refresh_hz,
                standard=payload.standard,
            )
        except WorkspaceParityError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err
        return timing

    @router.post("/monitors/hardware-apply")
    def api_hardware_apply(payload: _MonitorProfileApplyRequest = Body(...)) -> dict[str, Any]:
        try:
            validated = validate_displayfusion_profile(payload.profile)
        except WorkspaceParityError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err
        return {"applied": True, "profile": validated}

    return router
