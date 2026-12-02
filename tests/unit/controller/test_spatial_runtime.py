# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Tests for Pillar 2: Spatial Display, Lighting & Cooling Runtime Adapters."""

from __future__ import annotations

import sys
from pathlib import Path

from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = Path(__file__).resolve().parents[3] / "controller"
if str(_CONTROLLER_DIR) not in sys.path:
    sys.path.insert(0, str(_CONTROLLER_DIR))

from spatial_runtime import (  # noqa: E402
    build_brightness_command,
    build_cru_mode_command,
    build_spatial_runtime_router,
    build_window_snap_command,
    register_spatial_handlers,
)
from trigger_fabric import TriggerFabric  # noqa: E402
from workspace_parity import compute_cru_timing  # noqa: E402


def test_cross_platform_window_and_brightness_commands() -> None:
    zone = {"id": "zone-1", "x": 500, "y": 16, "width": 920, "height": 1048}

    x11 = build_window_snap_command(zone, backend="linux_x11", window_id="0x123")
    assert x11["argv"][0] == "xdotool"

    sway = build_window_snap_command(zone, backend="linux_sway", app_id="alacritty")
    assert sway["argv"][0] == "swaymsg"
    assert "920 px 1048 px" in sway["argv"][1]

    macos = build_window_snap_command(zone, backend="macos", app_id="Code")
    assert macos["argv"][0] == "osascript"

    remote = build_window_snap_command(zone, backend="ozma_remote", window_id="app-1")
    assert remote["ir_patch"]["op"] == "replace"

    ddc = build_brightness_command(65, backend="linux_ddc", display_id="2")
    assert ddc["argv"] == ["ddcutil", "--display", "2", "setvcp", "10", "65"]

    m1 = build_brightness_command(65, backend="macos_m1ddc", display_id="1")
    assert m1["argv"][0] == "m1ddc"

    timing = compute_cru_timing(2560, 1440, 144.0, "cvt_rb")
    xrandr_cmd = build_cru_mode_command(timing, output_name="DP-1")
    assert xrandr_cmd[:2] == ["xrandr", "--newmode"]
    assert xrandr_cmd[-2:] == ["--output", "DP-1"]


def test_trigger_fabric_binds_spatial_handlers() -> None:
    fabric = TriggerFabric()
    register_spatial_handlers(fabric, dry_run=True)

    fabric.upsert_flow(
        {
            "id": "snap-center",
            "trigger": {"kind": "hotkey", "hotkey": "Win+Up"},
            "actions": [
                {"kind": "display.zone_snap", "params": {"backend": "linux_sway", "zone_index": 1}},
                {"kind": "display.ddc_brightness", "params": {"brightness": 70, "backend": "linux_ddc"}},
            ],
        }
    )
    res = fabric.dispatch_event({"kind": "hotkey", "hotkey": "Win+Up"})
    assert res["matched_flows"] == 1
    assert res["traces"][0]["status"] == "ok"
    assert res["traces"][0]["steps"][0]["result"]["dry_run"] is True


def test_spatial_runtime_rest_api() -> None:
    app = FastAPI()
    app.include_router(build_spatial_runtime_router())
    client = TestClient(app)

    caps = client.get("/api/v1/spatial-runtime/capabilities")
    assert caps.status_code == 200
    assert "linux_sway" in caps.json()["window_backends"]
    assert "macos_m1ddc" in caps.json()["brightness_backends"]

    snap = client.post(
        "/api/v1/spatial-runtime/window/snap",
        json={"snap_x": 960, "snap_y": 540, "backend": "linux_x11", "dry_run": True},
    )
    assert snap.status_code == 200
    assert snap.json()["zone"]["id"] == "zone-1"

    bright = client.post(
        "/api/v1/spatial-runtime/display/brightness",
        json={"schedule": [{"time": "08:00", "brightness": 80}], "current_hhmm": "12:00", "dry_run": True},
    )
    assert bright.status_code == 200
    assert bright.json()["resolved"]["base_brightness"] == 80

    ambi = client.post(
        "/api/v1/spatial-runtime/lighting/ambilight",
        json={"pixels": [[(255, 0, 0), (0, 255, 0)]], "dry_run": True},
    )
    assert ambi.status_code == 200
    assert ambi.json()["dispatch"]["dry_run"] is True
