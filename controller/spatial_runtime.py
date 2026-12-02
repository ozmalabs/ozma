# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Pillar 2: Cross-platform runtime adapters for Spatial Display, Lighting & Cooling.

Translates Ozma's portable IR (zones, DDC schedules, CRU timings, Ambilight/WLED,
and cooling curves) into host-specific commands for Linux (X11/Sway/Hyprland/DDC/hwmon),
macOS (Accessibility/m1ddc), Windows, or Ozma Remote Display IR.
"""

from __future__ import annotations

import logging
import socket
import subprocess
from typing import Any, Mapping

from fastapi import APIRouter, Body, HTTPException
from pydantic import BaseModel, Field

from ambilight import (
    encode_adalight_packet,
    encode_wled_warls_packet,
    sample_ambilight_perimeter,
)
from cooling_control import evaluate_fan_curve
from twinkle_ddc import resolve_scheduled_brightness
from workspace_parity import resolve_zones, snap_point_to_zone

log = logging.getLogger("ozma.spatial_runtime")

WINDOW_BACKENDS = frozenset(
    {"linux_x11", "linux_sway", "linux_hyprland", "macos", "windows", "ozma_remote"}
)
BRIGHTNESS_BACKENDS = frozenset({"linux_ddc", "linux_xrandr", "macos_m1ddc", "ozma_remote"})


class SpatialRuntimeError(ValueError):
    """Raised when a runtime adapter request is invalid."""


def build_window_snap_command(
    zone: Mapping[str, Any],
    *,
    backend: str = "linux_x11",
    window_id: str = "",
    app_id: str = "",
) -> dict[str, Any]:
    """Build a host-specific command/patch to snap a window into ``zone``."""
    b = backend.strip().lower()
    if b not in WINDOW_BACKENDS:
        raise SpatialRuntimeError(f"unknown window backend `{backend}`")

    x = int(round(float(zone["x"])))
    y = int(round(float(zone["y"])))
    w = max(1, int(round(float(zone["width"]))))
    h = max(1, int(round(float(zone["height"]))))

    if b == "linux_x11":
        wid = window_id or ":ACTIVE:"
        argv = ["xdotool", "windowmove", wid, str(x), str(y), "windowsize", wid, str(w), str(h)]
        return {"backend": b, "argv": argv}

    if b == "linux_sway":
        criteria = f'[app_id="{app_id}"]' if app_id else ""
        argv = ["swaymsg", f"{criteria} floating enable, move position {x} px {y} px, resize set {w} px {h} px".strip()]
        return {"backend": b, "argv": argv}

    if b == "linux_hyprland":
        argv = ["hyprctl", "dispatch", "movewindowpixel", f"exact {x} {y}"]
        return {"backend": b, "argv": argv, "size": [w, h]}

    if b == "macos":
        target = app_id or "System Events"
        script = (
            f'tell application "System Events" to tell process "{target}" '
            f"to set {{position, size}} of front window to {{{{{x}, {y}}}, {{{w}, {h}}}}}"
        )
        return {"backend": b, "argv": ["osascript", "-e", script]}

    if b == "windows":
        return {
            "backend": b,
            "win32_move": {"hwnd": window_id, "x": x, "y": y, "width": w, "height": h},
        }

    return {
        "backend": "ozma_remote",
        "ir_patch": {
            "op": "replace",
            "path": f"/widgets/{window_id or 'active'}/layout",
            "value": {"x": x, "y": y, "width": w, "height": h, "zone": zone.get("id")},
        },
    }


def build_brightness_command(
    brightness: int,
    *,
    backend: str = "linux_ddc",
    display_id: str = "1",
) -> dict[str, Any]:
    """Build a host-specific DDC/CI or software brightness command."""
    b = backend.strip().lower()
    if b not in BRIGHTNESS_BACKENDS:
        raise SpatialRuntimeError(f"unknown brightness backend `{backend}`")
    pct = max(0, min(100, int(brightness)))

    if b == "linux_ddc":
        return {"backend": b, "argv": ["ddcutil", "--display", str(display_id), "setvcp", "10", str(pct)]}
    if b == "linux_xrandr":
        val = round(max(0.1, pct / 100.0), 2)
        return {"backend": b, "argv": ["xrandr", "--output", str(display_id), "--brightness", str(val)]}
    if b == "macos_m1ddc":
        return {"backend": b, "argv": ["m1ddc", "display", str(display_id), "set", "luminance", str(pct)]}
    return {"backend": "ozma_remote", "vcp": {"code": 0x10, "value": pct, "display_id": str(display_id)}}


def build_cru_mode_command(timing: Mapping[str, Any], *, output_name: str = "DP-1") -> list[str]:
    """Build a Linux `xrandr --newmode` command from a CRU timing dict."""
    pclk_mhz = round(float(timing["pixel_clock_khz"]) / 1000.0, 2)
    ha = int(timing["h_active"])
    hs_start = ha + int(timing["h_front_porch"])
    hs_end = hs_start + int(timing["h_sync_width"])
    htotal = int(timing["h_total"])
    va = int(timing["v_active"])
    vs_start = va + int(timing["v_front_porch"])
    vs_end = vs_start + int(timing["v_sync_width"])
    vtotal = int(timing["v_total"])
    hz = timing.get("refresh_hz", 60)
    mode_name = f"{ha}x{va}_{hz}"
    hsync = "+hsync" if timing.get("h_sync_positive", True) else "-hsync"
    vsync = "+vsync" if timing.get("v_sync_positive", False) else "-vsync"
    return [
        "xrandr",
        "--newmode",
        mode_name,
        str(pclk_mhz),
        str(ha),
        str(hs_start),
        str(hs_end),
        str(htotal),
        str(va),
        str(vs_start),
        str(vs_end),
        str(vtotal),
        hsync,
        vsync,
        "--output",
        output_name,
    ]


def dispatch_wled_udp(packet: bytes, host: str, port: int = 21324, *, dry_run: bool = True) -> dict[str, Any]:
    """Send a WLED DRGB packet over UDP (or return metadata in ``dry_run`` mode)."""
    if dry_run:
        return {"sent": False, "dry_run": True, "host": host, "port": port, "bytes": len(packet)}
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        sent = sock.sendto(packet, (host, int(port)))
    finally:
        sock.close()
    return {"sent": True, "dry_run": False, "host": host, "port": port, "bytes": sent}


def execute_argv(argv: list[str], *, dry_run: bool = True) -> dict[str, Any]:
    """Execute a built command safely (or return dry-run preview)."""
    if dry_run:
        return {"executed": False, "dry_run": True, "argv": argv}
    proc = subprocess.run(argv, capture_output=True, text=True, timeout=5, check=False)
    return {
        "executed": True,
        "dry_run": False,
        "argv": argv,
        "returncode": proc.returncode,
        "stdout": proc.stdout[:512],
        "stderr": proc.stderr[:512],
    }


def register_spatial_handlers(fabric: Any, *, dry_run: bool = True) -> None:
    """Bind Pillar 2 runtime adapters to a ``TriggerFabric`` instance."""

    def _on_zone_snap(params: dict[str, Any]) -> dict[str, Any]:
        layout = params.get("layout") or {"kind": "priority_grid", "zone_count": 3}
        zones = resolve_zones(layout, float(params.get("viewport_w", 1920)), float(params.get("viewport_h", 1080)))
        idx = int(params.get("zone_index", 0))
        zone = zones[min(max(0, idx), len(zones) - 1)]
        cmd = build_window_snap_command(
            zone,
            backend=str(params.get("backend", "ozma_remote")),
            window_id=str(params.get("window_id", "")),
            app_id=str(params.get("app_id", "")),
        )
        if "argv" in cmd:
            return execute_argv(cmd["argv"], dry_run=dry_run)
        return cmd

    def _on_ddc_brightness(params: dict[str, Any]) -> dict[str, Any]:
        cmd = build_brightness_command(
            int(params.get("brightness", 80)),
            backend=str(params.get("backend", "linux_ddc")),
            display_id=str(params.get("display_id", "1")),
        )
        if "argv" in cmd:
            return execute_argv(cmd["argv"], dry_run=dry_run)
        return cmd

    def _on_ambilight(params: dict[str, Any]) -> dict[str, Any]:
        leds = sample_ambilight_perimeter(params.get("pixels") or [[(255, 255, 255)]])
        pkt = encode_wled_warls_packet(leds)
        return dispatch_wled_udp(pkt, str(params.get("host", "127.0.0.1")), dry_run=dry_run)

    def _on_cooling(params: dict[str, Any]) -> dict[str, Any]:
        return evaluate_fan_curve(
            params.get("points") or [(30.0, 20.0), (80.0, 100.0)],
            params.get("sensor_temps_c") or [float(params.get("temp", 50.0))],
        )

    fabric.register_handler("display.zone_snap", _on_zone_snap)
    fabric.register_handler("display.ddc_brightness", _on_ddc_brightness)
    fabric.register_handler("lighting.ambilight", _on_ambilight)
    fabric.register_handler("cooling.curve", _on_cooling)


class _WindowSnapRequest(BaseModel):
    layout: dict[str, Any] = Field(default_factory=lambda: {"kind": "priority_grid", "zone_count": 3})
    viewport_w: float = 1920.0
    viewport_h: float = 1080.0
    snap_x: float | None = None
    snap_y: float | None = None
    zone_index: int = 0
    backend: str = "linux_x11"
    window_id: str = ""
    app_id: str = ""
    dry_run: bool = True


class _BrightnessApplyRequest(BaseModel):
    schedule: list[dict[str, Any]] = Field(default_factory=list)
    current_hhmm: str = "12:00"
    idle_seconds: float = 0.0
    idle_timeout_sec: float = 0.0
    idle_dim_percent: int = 20
    monitor_offsets: dict[str, int] = Field(default_factory=dict)
    backend: str = "linux_ddc"
    display_id: str = "1"
    dry_run: bool = True


class _AmbilightDispatchRequest(BaseModel):
    pixels: list[list[tuple[int, int, int]]]
    top_leds: int = 8
    right_leds: int = 4
    bottom_leds: int = 8
    left_leds: int = 4
    protocol: str = "wled"
    host: str = "127.0.0.1"
    port: int = 21324
    dry_run: bool = True


def build_spatial_runtime_router() -> APIRouter:
    """Build `/api/v1/spatial-runtime/*` FastAPI router."""
    router = APIRouter(prefix="/api/v1/spatial-runtime", tags=["spatial-runtime"])

    @router.get("/capabilities")
    def get_capabilities() -> dict[str, Any]:
        return {
            "window_backends": sorted(WINDOW_BACKENDS),
            "brightness_backends": sorted(BRIGHTNESS_BACKENDS),
        }

    @router.post("/window/snap")
    def api_window_snap(payload: _WindowSnapRequest = Body(...)) -> dict[str, Any]:
        try:
            zones = resolve_zones(payload.layout, payload.viewport_w, payload.viewport_h)
            if payload.snap_x is not None and payload.snap_y is not None:
                zone = snap_point_to_zone(zones, payload.snap_x, payload.snap_y) or zones[0]
            else:
                zone = zones[min(max(0, payload.zone_index), len(zones) - 1)]
            cmd = build_window_snap_command(
                zone, backend=payload.backend, window_id=payload.window_id, app_id=payload.app_id
            )
            exec_res = execute_argv(cmd["argv"], dry_run=payload.dry_run) if "argv" in cmd else cmd
            return {"zone": zone, "command": cmd, "execution": exec_res}
        except Exception as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.post("/display/brightness")
    def api_display_brightness(payload: _BrightnessApplyRequest = Body(...)) -> dict[str, Any]:
        try:
            resolved = resolve_scheduled_brightness(
                payload.schedule,
                payload.current_hhmm,
                idle_seconds=payload.idle_seconds,
                idle_timeout_sec=payload.idle_timeout_sec,
                idle_dim_percent=payload.idle_dim_percent,
                monitor_offsets=payload.monitor_offsets,
            )
            cmd = build_brightness_command(
                resolved["base_brightness"], backend=payload.backend, display_id=payload.display_id
            )
            exec_res = execute_argv(cmd["argv"], dry_run=payload.dry_run) if "argv" in cmd else cmd
            return {"resolved": resolved, "command": cmd, "execution": exec_res}
        except Exception as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.post("/lighting/ambilight")
    def api_lighting_ambilight(payload: _AmbilightDispatchRequest = Body(...)) -> dict[str, Any]:
        leds = sample_ambilight_perimeter(
            payload.pixels,
            top_leds=payload.top_leds,
            right_leds=payload.right_leds,
            bottom_leds=payload.bottom_leds,
            left_leds=payload.left_leds,
        )
        if payload.protocol == "adalight":
            pkt = encode_adalight_packet(leds)
            return {"leds_count": len(leds), "protocol": "adalight", "packet_hex": pkt.hex()}
        pkt = encode_wled_warls_packet(leds)
        dispatch = dispatch_wled_udp(pkt, payload.host, payload.port, dry_run=payload.dry_run)
        return {"leds_count": len(leds), "protocol": "wled", "dispatch": dispatch}

    return router
