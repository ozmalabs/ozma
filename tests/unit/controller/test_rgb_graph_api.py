# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit tests for Phase C RGB Graph Controller API, NodeParityClient, and Lighting Studio."""

from __future__ import annotations

import json

from fastapi import FastAPI
from fastapi.testclient import TestClient
import httpx
import pytest

from hardware_parity_api import build_hardware_parity_router
from node_parity_client import NodeParityClient
import ozma_apps


@pytest.mark.asyncio
async def test_node_parity_client_rgb_graph_roundtrip() -> None:
    seen: list[tuple[str, str]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append((request.method, request.url.path))
        if request.url.path == "/api/v1/node/rgb/graph/drivers":
            return httpx.Response(200, json={"drivers": [{"kind": "wled_udp"}]})
        if request.url.path == "/api/v1/node/rgb/graph/layout":
            body = json.loads(request.content or b"{}") if request.method == "POST" else {}
            return httpx.Response(
                200,
                json=body or {"canvas_w": 320.0, "canvas_h": 200.0, "canvas_d": 100.0, "presentation_mode": "2d", "devices": []},
            )
        if request.url.path == "/api/v1/node/rgb/graph/effect":
            body = json.loads(request.content or b"{}") if request.method == "POST" else {}
            return httpx.Response(200, json=body or {"preset": "rainbow_wave"})
        if request.url.path == "/api/v1/node/rgb/graph/frame":
            return httpx.Response(200, json={"preset": "rainbow_wave", "frames": {"strip-1": [[1, 2, 3]]}})
        return httpx.Response(404, json={"detail": "not found"})

    client = NodeParityClient(
        "http://node.local:8080",
        api_token="tok-123",
        transport=httpx.MockTransport(handler),
    )
    drivers = await client.rgb_graph_drivers()
    assert drivers["drivers"][0]["kind"] == "wled_udp"

    layout = await client.rgb_graph_set_layout(
        {"room_id": "studio", "canvas_w": 320.0, "canvas_h": 200.0, "canvas_d": 100.0, "presentation_mode": "3d", "devices": []}
    )
    assert layout["presentation_mode"] == "3d"
    assert layout["room_id"] == "studio"

    effect = await client.rgb_graph_set_effect({"preset": "aurora"})
    assert effect["preset"] == "aurora"

    frame = await client.rgb_graph_frame()
    assert frame["frames"]["strip-1"] == [[1, 2, 3]]
    assert ("POST", "/api/v1/node/rgb/graph/layout") in seen


def test_hardware_parity_signalrgb_import_route() -> None:
    app = FastAPI()
    app.include_router(build_hardware_parity_router())
    client = TestClient(app)

    signalrgb_doc = json.dumps(
        {
            "format": "signalrgb",
            "room_id": "office",
            "canvas": {"width": 320, "height": 200, "depth": 100},
            "effect": {"preset": "aurora"},
            "devices": [{"id": "led-1", "name": "Desk", "x": 10, "y": 20, "z": 5, "leds": [[0, 0, 0]]}],
        }
    )
    resp = client.post(
        "/api/v1/hardware-parity/node/rgb/graph/import",
        json={"name": "office.signalrgb", "content": signalrgb_doc},
    )
    assert resp.status_code == 200
    body = resp.json()
    assert body["format"] == "signalrgb"
    assert body["lossless"] is True
    assert body["rgb_graph"]["layout"]["room_id"] == "office"
    assert body["rgb_graph"]["layout"]["presentation_mode"] == "3d"


def test_lighting_studio_reference_app_registered() -> None:
    apps = {app.app_id: app for app in ozma_apps._reference_apps()}
    assert "lighting-studio" in apps
    studio = apps["lighting-studio"]
    assert studio.interactive is True
    capabilities = {b.capability for b in studio.fabric_bindings}
    assert {"rgb.spatial_graph", "rgb.effect_shader", "rgb.signalrgb_import"} <= capabilities
