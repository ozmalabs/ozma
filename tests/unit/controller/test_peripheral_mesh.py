# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Tests for Pillar 4: Unified Remote, Input, Camera & Peripheral Mesh."""

from __future__ import annotations

import sys
from pathlib import Path

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = Path(__file__).resolve().parents[3] / "controller"
if str(_CONTROLLER_DIR) not in sys.path:
    sys.path.insert(0, str(_CONTROLLER_DIR))

from peripheral_mesh import (  # noqa: E402
    PeripheralMeshEngine,
    PeripheralMeshError,
    build_peripheral_mesh_router,
)


def test_synergy_edge_transition_and_clipboard_hub() -> None:
    mesh = PeripheralMeshEngine()
    mesh.register_node_screen("workstation", width=2560, height=1440)
    mesh.register_node_screen("laptop", width=1920, height=1080)
    mesh.link_edge("workstation", "right", "laptop")
    mesh.link_edge("laptop", "left", "workstation")

    step = mesh.step_pointer("workstation", 2565, 720)
    assert step["transitioned"] is True
    assert step["active_node"] == "laptop"
    assert step["x"] == 0.0
    assert step["y"] == 540.0

    mesh.push_clipboard(source_node="workstation", content="ssh ozma@node-1", pinned=True)
    mesh.push_clipboard(source_node="laptop", content="temporary note", pinned=False)
    assert len(mesh.query_clipboard(pinned_only=True)) == 1
    assert mesh.query_clipboard(query="ozma@")[0]["source_node"] == "workstation"


def test_virtual_display_camera_and_usbip_locks() -> None:
    mesh = PeripheralMeshEngine()
    vdisp = mesh.configure_virtual_display(
        "ipad-sidecar", host_node="workstation", client_node="ipad", width=2388, height=1668
    )
    assert vdisp["touch_enabled"] is True

    cam = mesh.configure_camera_pipeline(
        "phone-cam",
        source_node="pixel-9",
        sink="macos_cmio",
        background_blur=0.6,
        auto_frame=True,
        white_balance_k=5200,
    )
    assert cam["sink"] == "macos_cmio"
    assert cam["background_blur"] == 0.6

    mesh.publish_usb_device("1-2.1", host_node="desk-hub", vid_pid="0fd9:0084", product="Facecam")
    mesh.attach_usb_device("1-2.1", client_node="workstation")
    with pytest.raises(PeripheralMeshError, match="already attached"):
        mesh.attach_usb_device("1-2.1", client_node="laptop")
    detached = mesh.detach_usb_device("1-2.1")
    assert detached["attached_to"] is None


def test_peripheral_mesh_rest_api() -> None:
    app = FastAPI()
    app.include_router(build_peripheral_mesh_router())
    client = TestClient(app)

    assert client.post("/api/v1/peripheral-mesh/input/screen", json={"node_id": "a", "width": 1920, "height": 1080}).status_code == 200
    assert client.post("/api/v1/peripheral-mesh/input/screen", json={"node_id": "b", "width": 1920, "height": 1080}).status_code == 200
    assert client.post("/api/v1/peripheral-mesh/input/edge", json={"from_node": "a", "edge": "right", "to_node": "b"}).status_code == 200

    mv = client.post("/api/v1/peripheral-mesh/input/pointer", json={"node_id": "a", "x": 1925, "y": 540})
    assert mv.status_code == 200
    assert mv.json()["active_node"] == "b"

    assert client.post("/api/v1/peripheral-mesh/clipboard", json={"source_node": "a", "content": "hello", "pinned": True}).status_code == 200
    assert len(client.get("/api/v1/peripheral-mesh/clipboard?pinned_only=true").json()["items"]) == 1

    assert client.post("/api/v1/peripheral-mesh/usb/publish", json={"bus_id": "2-1", "host_node": "a", "vid_pid": "1234:5678", "product": "DAC"}).status_code == 200
    assert client.post("/api/v1/peripheral-mesh/usb/attach", json={"bus_id": "2-1", "client_node": "b"}).status_code == 200
    assert client.post("/api/v1/peripheral-mesh/usb/attach", json={"bus_id": "2-1", "client_node": "c"}).status_code == 409
