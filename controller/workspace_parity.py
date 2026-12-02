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


def build_workspace_parity_router() -> APIRouter:
    """Build FastAPI router for FancyZones, DisplayFusion, and MagicMirror² parity."""
    router = APIRouter(prefix="/api/v1/display/workspace", tags=["display-workspace"])

    @router.get("/capabilities")
    def get_capabilities() -> dict[str, Any]:
        return {
            "zone_layout_kinds": sorted(ZONE_LAYOUT_KINDS),
            "magic_mirror_regions": list(MAGIC_MIRROR_REGIONS),
            "wallpaper_span_modes": sorted(WALLPAPER_SPAN_MODES),
            "window_rule_actions": sorted(WINDOW_RULE_ACTIONS),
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

    return router
