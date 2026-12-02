# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Tests for Pillar 3: Unified Audio Matrix, DSP & Multi-Room Fabric."""

from __future__ import annotations

import sys
from pathlib import Path

from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = Path(__file__).resolve().parents[3] / "controller"
if str(_CONTROLLER_DIR) not in sys.path:
    sys.path.insert(0, str(_CONTROLLER_DIR))

from audio_fabric import (  # noqa: E402
    AudioMatrixEngine,
    build_audio_fabric_router,
    register_audio_handlers,
)
from trigger_fabric import TriggerFabric  # noqa: E402


def test_audio_matrix_dsp_and_room_groups() -> None:
    engine = AudioMatrixEngine()
    route = engine.set_crosspoint("mic-usb", "bus-stream", gain_db=-6.0, channels=[0, 1])
    assert abs(route["linear_gain"] - 0.501187) < 1e-4
    muted = engine.set_crosspoint("game-capture", "bus-stream", gain_db=0.0, muted=True)
    assert muted["linear_gain"] == 0.0

    dsp = engine.set_bus_dsp(
        "bus-stream",
        eq_bands=[{"freq_hz": 120.0, "gain_db": -3.0, "q": 1.2}],
        compressor={"threshold_db": -18.0, "ratio": 4.0},
        noise_gate_db=-52.0,
        delay_ms=12.5,
    )
    assert dsp["delay_ms"] == 12.5
    assert len(dsp["eq_bands"]) == 1

    group = engine.upsert_room_group(
        "downstairs",
        master_node="living-room",
        group_volume=0.8,
        members=[
            {"node_id": "living-room", "trim": 1.0, "clock_offset_ms": 0.0},
            {"node_id": "kitchen", "trim": 0.75, "clock_offset_ms": 4.2},
        ],
    )
    assert group["members"][1]["effective_volume"] == 0.6
    assert group["members"][1]["clock_offset_ms"] == 4.2


def test_trigger_fabric_binds_audio_handlers() -> None:
    fabric = TriggerFabric()
    engine = register_audio_handlers(fabric)
    fabric.upsert_flow(
        {
            "id": "route-mic",
            "trigger": {"kind": "surface_button", "surface_id": "deck-1", "control_id": "btn-mic"},
            "actions": [
                {"kind": "audio.route", "params": {"source_id": "mic-1", "sink_id": "obs", "gain_db": 0.0}}
            ],
        }
    )
    res = fabric.dispatch_event({"kind": "surface_button", "surface_id": "deck-1", "control_id": "btn-mic"})
    assert res["matched_flows"] == 1
    assert len(engine.snapshot()["crosspoints"]) == 1


def test_audio_fabric_rest_api() -> None:
    app = FastAPI()
    app.include_router(build_audio_fabric_router())
    client = TestClient(app)

    cp = client.post(
        "/api/v1/audio-fabric/matrix/crosspoint",
        json={"source_id": "browser", "sink_id": "headphones", "gain_db": -3.0},
    )
    assert cp.status_code == 200
    assert cp.json()["source_id"] == "browser"

    dsp = client.post(
        "/api/v1/audio-fabric/dsp/bus",
        json={"bus_id": "headphones", "noise_gate_db": -60.0, "delay_ms": 0.0},
    )
    assert dsp.status_code == 200

    grp = client.post(
        "/api/v1/audio-fabric/rooms/group",
        json={
            "group_id": "all-home",
            "master_node": "office",
            "group_volume": 0.5,
            "members": [{"node_id": "office", "trim": 1.0}],
        },
    )
    assert grp.status_code == 200

    snap = client.get("/api/v1/audio-fabric/snapshot")
    assert snap.status_code == 200
    assert len(snap.json()["crosspoints"]) == 1
    assert len(snap.json()["bus_dsp"]) == 1
    assert len(snap.json()["room_groups"]) == 1
