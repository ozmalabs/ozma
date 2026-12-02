# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Tests for Pillar 1: Unified Trigger -> Condition -> Action Fabric."""

from __future__ import annotations

import sys
from pathlib import Path

from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = Path(__file__).resolve().parents[3] / "controller"
if str(_CONTROLLER_DIR) not in sys.path:
    sys.path.insert(0, str(_CONTROLLER_DIR))

from trigger_fabric import TriggerFabric, build_trigger_fabric_router  # noqa: E402


def test_trigger_fabric_surface_sensor_and_hotkey_flows() -> None:
    fabric = TriggerFabric()
    dispatched: list[tuple[str, dict]] = []
    fabric.register_handler("audio.volume", lambda p: dispatched.append(("audio.volume", p)) or p)
    fabric.register_handler("cooling.curve", lambda p: dispatched.append(("cooling.curve", p)) or p)
    fabric.register_handler("hid.type", lambda p: dispatched.append(("hid.type", p)) or p)

    # Stream Deck / Touch Portal intent: fader -> audio volume + surface feedback
    fabric.upsert_flow(
        {
            "id": "fader-mic",
            "trigger": {"kind": "surface_fader", "surface_id": "deck-1", "control_id": "fader-1"},
            "actions": [
                {"kind": "audio.volume", "params": {"bus": "mic", "level": "{{event.value}}"}},
            ],
            "surface_feedback": {"control_id": "fader-1", "label": "Mic {{event.value}}%"},
        }
    )

    # ESPHome / thermal intent: sensor threshold -> cooling curve
    fabric.upsert_flow(
        {
            "id": "high-temp-fan",
            "trigger": {"kind": "sensor_threshold", "sensor_id": "cpu-pkg", "threshold": 75.0, "op": "gt"},
            "condition": {"scenario_id": "gaming"},
            "actions": [{"kind": "cooling.curve", "params": {"profile": "turbo", "temp": "{{event.value}}"}}],
        }
    )

    # AHK / macro intent: window-conditional hotkey -> HID type
    fabric.upsert_flow(
        {
            "id": "code-snippet",
            "trigger": {"kind": "hotkey", "hotkey": "Ctrl+Alt+s"},
            "condition": {"app_id": "code.exe", "title_contains": "ozma"},
            "actions": [{"kind": "hid.type", "params": {"text": "pytest -q"}}],
        }
    )

    res1 = fabric.dispatch_event(
        {"kind": "surface_fader", "surface_id": "deck-1", "control_id": "fader-1", "value": 80}
    )
    assert res1["matched_flows"] == 1
    assert res1["surface_feedback"][0]["label"] == "Mic 80%"
    assert dispatched[0] == ("audio.volume", {"bus": "mic", "level": "80"})

    # Condition mismatch does not fire
    res2_miss = fabric.dispatch_event(
        {"kind": "sensor_threshold", "sensor_id": "cpu-pkg", "value": 82.0, "scenario_id": "idle"}
    )
    assert res2_miss["matched_flows"] == 0

    res2_hit = fabric.dispatch_event(
        {"kind": "sensor_threshold", "sensor_id": "cpu-pkg", "value": 82.0, "scenario_id": "gaming"}
    )
    assert res2_hit["matched_flows"] == 1

    res3 = fabric.dispatch_event(
        {"kind": "hotkey", "hotkey": "Ctrl+Alt+s", "app_id": "code.exe", "title": "ozma/main.py"}
    )
    assert res3["matched_flows"] == 1
    assert dispatched[-1] == ("hid.type", {"text": "pytest -q"})


def test_trigger_fabric_rest_api() -> None:
    app = FastAPI()
    app.include_router(build_trigger_fabric_router())
    client = TestClient(app)

    caps = client.get("/api/v1/trigger-fabric/capabilities")
    assert caps.status_code == 200
    assert "surface_button" in caps.json()["trigger_kinds"]
    assert "agent.prompt" in caps.json()["action_kinds"]

    up = client.post(
        "/api/v1/trigger-fabric/flows",
        json={
            "id": "n8n-webhook-scene",
            "trigger": {"kind": "webhook", "topic": "obs.live"},
            "actions": [{"kind": "scenario.activate", "params": {"scenario": "streaming"}}],
        },
    )
    assert up.status_code == 200

    disp = client.post(
        "/api/v1/trigger-fabric/events/dispatch",
        json={"kind": "webhook", "topic": "obs.live"},
    )
    assert disp.status_code == 200
    assert disp.json()["matched_flows"] == 1
    assert disp.json()["traces"][0]["status"] == "ok"
