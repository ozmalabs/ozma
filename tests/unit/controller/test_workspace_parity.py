# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Tests for FancyZones, DisplayFusion, and MagicMirror² workspace parity."""

from __future__ import annotations

import json
import sys
from pathlib import Path

from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = Path(__file__).resolve().parents[3] / "controller"
if str(_CONTROLLER_DIR) not in sys.path:
    sys.path.insert(0, str(_CONTROLLER_DIR))

from display_importers.registry import import_source  # noqa: E402
from workspace_parity import (  # noqa: E402
    MAGIC_MIRROR_REGIONS,
    build_workspace_parity_router,
    compute_wallpaper_span_crops,
    evaluate_window_rules,
    resolve_zones,
    snap_point_to_zone,
    split_monitor,
)


def test_fancyzones_layout_resolve_and_snap() -> None:
    zones = resolve_zones({"kind": "priority_grid", "zone_count": 3, "spacing_px": 16}, 1920, 1080)
    assert len(zones) == 3
    assert zones[1]["width"] > zones[0]["width"]
    snapped = snap_point_to_zone(zones, 960, 540, sensitivity_radius_px=20)
    assert snapped is not None
    assert snapped["id"] == "zone-1"


def test_magicmirror_regions_resolve() -> None:
    zones = resolve_zones({"kind": "magic_mirror_regions"}, 1920, 1080)
    assert len(zones) == len(MAGIC_MIRROR_REGIONS)
    assert [z["region"] for z in zones] == list(MAGIC_MIRROR_REGIONS)


def test_displayfusion_split_wallpaper_span_and_rules() -> None:
    ultrawide = {"id": "DP-1", "x": 0, "y": 0, "width": 5120, "height": 1440, "primary": True}
    splits = split_monitor(ultrawide, rows=1, cols=2)
    assert len(splits) == 2
    assert splits[0]["width"] == 2560.0
    assert splits[1]["x"] == 2560.0

    crops = compute_wallpaper_span_crops(splits, mode="span_all")
    assert crops[0]["uv_rect"] == [0.0, 0.0, 0.5, 1.0]
    assert crops[1]["uv_rect"] == [0.5, 0.0, 0.5, 1.0]

    matched = evaluate_window_rules(
        [
            {
                "id": "r1",
                "match_app_id": "code",
                "match_title_contains": "ozma",
                "action": "snap_to_zone",
                "target_id": "zone-1",
            }
        ],
        app_id="Code",
        title="ozma - workspace",
    )
    assert len(matched) == 1
    assert matched[0]["action"] == "snap_to_zone"


def test_fancyzones_and_displayfusion_importers() -> None:
    fz_payload = {
        "custom-layouts": [
            {
                "uuid": "{1111}",
                "name": "Dev Canvas",
                "type": "canvas",
                "info": {
                    "ref-width": 1920,
                    "ref-height": 1080,
                    "zones": [
                        {"X": 0, "Y": 0, "width": 960, "height": 1080},
                        {"X": 960, "Y": 0, "width": 960, "height": 1080},
                    ],
                },
            }
        ]
    }
    fz_res = import_source("custom-layouts.json", json.dumps(fz_payload).encode(), format="fancyzones")
    assert fz_res.format == "fancyzones"
    assert len(fz_res.widgets) == 2
    assert fz_res.widgets[0]["layout"]["width"] == 960.0

    df_payload = {
        "name": "Ultrawide Dual",
        "wallpaper_span_mode": "span_all",
        "monitors": [
            {"id": "DP-1", "x": 0, "y": 0, "width": 3840, "height": 1080, "split_rows": 1, "split_cols": 2}
        ],
        "window_rules": [{"id": "r1", "match_app_id": "kitty", "action": "move_to_monitor"}],
    }
    df_res = import_source("displayfusion_profile.json", json.dumps(df_payload).encode(), format="displayfusion")
    assert df_res.format == "displayfusion"
    assert len(df_res.widgets) == 2
    assert df_res.extensions["displayfusion"]["wallpaper_crops"][1]["uv_rect"] == [0.5, 0.0, 0.5, 1.0]


def test_workspace_parity_rest_api() -> None:
    app = FastAPI()
    app.include_router(build_workspace_parity_router())
    client = TestClient(app)

    caps = client.get("/api/v1/display/workspace/capabilities")
    assert caps.status_code == 200
    assert "priority_grid" in caps.json()["zone_layout_kinds"]
    assert "span_all" in caps.json()["wallpaper_span_modes"]

    resolved = client.post(
        "/api/v1/display/workspace/zones/resolve",
        json={"layout": {"kind": "columns", "zone_count": 2}, "viewport_w": 1920, "viewport_h": 1080, "snap_x": 1500, "snap_y": 500},
    )
    assert resolved.status_code == 200
    assert resolved.json()["snapped_zone"]["id"] == "zone-1"

    split_resp = client.post(
        "/api/v1/display/workspace/monitors/split",
        json={"monitor": {"id": "HDMI-1", "width": 3840, "height": 2160}, "rows": 2, "cols": 2},
    )
    assert split_resp.status_code == 200
    assert len(split_resp.json()["virtual_monitors"]) == 4
