# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Pillar 4: Unified Remote, Input, Camera & Peripheral Mesh.

Delivers intent parity with Synergy/Mouse Without Borders, Clipboard Managers,
spacedesk, Phone Virtual Webcam, Elgato Camera Hub, VirtualHere (USB/IP),
and RDP/VNC/Sunshine/Moonlight/Parsec over one Ozma mesh fabric.
"""

from __future__ import annotations

import hashlib
import time
from typing import Any

from fastapi import APIRouter, Body, HTTPException
from pydantic import BaseModel

EDGE_DIRECTIONS = frozenset({"left", "right", "top", "bottom"})
CLIPBOARD_FORMATS = frozenset({"text/plain", "text/html", "image/png", "file_ref"})
CAMERA_SINKS = frozenset({"v4l2loopback", "macos_cmio", "windows_mf", "ozma_webrtc"})


class PeripheralMeshError(ValueError):
    """Raised when a peripheral mesh operation is invalid."""


class PeripheralMeshEngine:
    """Unified edge-HID, clipboard history, virtual camera/display, and USB/IP broker."""

    def __init__(self) -> None:
        self._nodes: dict[str, dict[str, Any]] = {}
        self._edges: list[dict[str, Any]] = []
        self._active_node: str = ""
        self._clipboard: list[dict[str, Any]] = []
        self._virtual_displays: dict[str, dict[str, Any]] = {}
        self._cameras: dict[str, dict[str, Any]] = {}
        self._usb_devices: dict[str, dict[str, Any]] = {}

    # ── Synergy / Edge-transition HID ────────────────────────────────────────
    def register_node_screen(
        self, node_id: str, *, width: int = 1920, height: int = 1080
    ) -> dict[str, Any]:
        nid = str(node_id).strip()
        if not nid:
            raise PeripheralMeshError("`node_id` is required")
        screen = {"node_id": nid, "width": max(1, int(width)), "height": max(1, int(height))}
        self._nodes[nid] = screen
        if not self._active_node:
            self._active_node = nid
        return screen

    def link_edge(self, from_node: str, edge: str, to_node: str) -> dict[str, Any]:
        e = str(edge).strip().lower()
        if e not in EDGE_DIRECTIONS:
            raise PeripheralMeshError(f"unknown edge `{edge}`")
        if from_node not in self._nodes or to_node not in self._nodes:
            raise PeripheralMeshError("both `from_node` and `to_node` must be registered")
        link = {"from_node": from_node, "edge": e, "to_node": to_node}
        self._edges = [
            x for x in self._edges if not (x["from_node"] == from_node and x["edge"] == e)
        ]
        self._edges.append(link)
        return link

    def step_pointer(self, node_id: str, x: float, y: float) -> dict[str, Any]:
        """Evaluate pointer coordinates and perform Synergy-style edge transition if crossed."""
        if node_id not in self._nodes:
            raise PeripheralMeshError(f"unknown node `{node_id}`")
        src = self._nodes[node_id]
        w, h = float(src["width"]), float(src["height"])

        crossed_edge: str | None = None
        if x < 0:
            crossed_edge = "left"
        elif x >= w:
            crossed_edge = "right"
        elif y < 0:
            crossed_edge = "top"
        elif y >= h:
            crossed_edge = "bottom"

        if crossed_edge:
            match = next(
                (
                    link
                    for link in self._edges
                    if link["from_node"] == node_id and link["edge"] == crossed_edge
                ),
                None,
            )
            if match:
                dst = self._nodes[match["to_node"]]
                dw, dh = float(dst["width"]), float(dst["height"])
                nx = max(0.0, min(dw - 1.0, (dw - 1.0) if crossed_edge == "left" else 0.0 if crossed_edge == "right" else (x / w) * dw))
                ny = max(0.0, min(dh - 1.0, (dh - 1.0) if crossed_edge == "top" else 0.0 if crossed_edge == "bottom" else (y / h) * dh))
                self._active_node = dst["node_id"]
                return {
                    "transitioned": True,
                    "active_node": self._active_node,
                    "x": round(nx, 1),
                    "y": round(ny, 1),
                }

        self._active_node = node_id
        return {
            "transitioned": False,
            "active_node": node_id,
            "x": round(max(0.0, min(w - 1.0, x)), 1),
            "y": round(max(0.0, min(h - 1.0, y)), 1),
        }

    # ── Clipboard History Hub ────────────────────────────────────────────────
    def push_clipboard(
        self,
        *,
        source_node: str,
        fmt: str = "text/plain",
        content: str,
        pinned: bool = False,
    ) -> dict[str, Any]:
        if fmt not in CLIPBOARD_FORMATS:
            raise PeripheralMeshError(f"unsupported clipboard format `{fmt}`")
        digest = hashlib.sha256(f"{fmt}:{content}".encode("utf-8")).hexdigest()[:16]
        self._clipboard = [c for c in self._clipboard if c["id"] != digest]
        entry = {
            "id": digest,
            "source_node": source_node,
            "format": fmt,
            "content": content,
            "pinned": bool(pinned),
            "ts": round(time.time(), 3),
        }
        self._clipboard.insert(0, entry)
        self._clipboard = self._clipboard[:100]
        return entry

    def query_clipboard(self, *, query: str = "", pinned_only: bool = False) -> list[dict[str, Any]]:
        q = query.strip().lower()
        return [
            c
            for c in self._clipboard
            if (not pinned_only or c["pinned"])
            and (not q or q in c["content"].lower())
        ]

    # ── Virtual Display (spacedesk) & Camera Hub ─────────────────────────────
    def configure_virtual_display(
        self,
        display_id: str,
        *,
        host_node: str,
        client_node: str,
        width: int = 1920,
        height: int = 1080,
        refresh_hz: float = 60.0,
        touch_enabled: bool = True,
    ) -> dict[str, Any]:
        spec = {
            "display_id": display_id,
            "host_node": host_node,
            "client_node": client_node,
            "width": max(64, int(width)),
            "height": max(64, int(height)),
            "refresh_hz": float(refresh_hz),
            "touch_enabled": bool(touch_enabled),
        }
        self._virtual_displays[display_id] = spec
        return spec

    def configure_camera_pipeline(
        self,
        camera_id: str,
        *,
        source_node: str,
        sink: str = "v4l2loopback",
        background_blur: float = 0.0,
        lut: str | None = None,
        auto_frame: bool = False,
        exposure: float = 0.0,
        white_balance_k: int = 5600,
    ) -> dict[str, Any]:
        if sink not in CAMERA_SINKS:
            raise PeripheralMeshError(f"unknown camera sink `{sink}`")
        cam = {
            "camera_id": camera_id,
            "source_node": source_node,
            "sink": sink,
            "background_blur": max(0.0, min(1.0, float(background_blur))),
            "lut": lut,
            "auto_frame": bool(auto_frame),
            "exposure": float(exposure),
            "white_balance_k": max(2000, min(10000, int(white_balance_k))),
        }
        self._cameras[camera_id] = cam
        return cam

    # ── USB/IP Device Sharing (VirtualHere intent) ───────────────────────────
    def publish_usb_device(
        self, bus_id: str, *, host_node: str, vid_pid: str, product: str
    ) -> dict[str, Any]:
        dev = {
            "bus_id": bus_id,
            "host_node": host_node,
            "vid_pid": vid_pid,
            "product": product,
            "attached_to": None,
        }
        self._usb_devices[bus_id] = dev
        return dev

    def attach_usb_device(self, bus_id: str, *, client_node: str) -> dict[str, Any]:
        if bus_id not in self._usb_devices:
            raise PeripheralMeshError(f"unknown USB device `{bus_id}`")
        dev = self._usb_devices[bus_id]
        if dev["attached_to"] and dev["attached_to"] != client_node:
            raise PeripheralMeshError(
                f"USB device `{bus_id}` is already attached to `{dev['attached_to']}`"
            )
        dev["attached_to"] = client_node
        return dev

    def detach_usb_device(self, bus_id: str) -> dict[str, Any]:
        if bus_id not in self._usb_devices:
            raise PeripheralMeshError(f"unknown USB device `{bus_id}`")
        self._usb_devices[bus_id]["attached_to"] = None
        return self._usb_devices[bus_id]


class _NodeScreenReq(BaseModel):
    node_id: str
    width: int = 1920
    height: int = 1080


class _EdgeLinkReq(BaseModel):
    from_node: str
    edge: str
    to_node: str


class _PointerStepReq(BaseModel):
    node_id: str
    x: float
    y: float


class _ClipboardPushReq(BaseModel):
    source_node: str
    fmt: str = "text/plain"
    content: str
    pinned: bool = False


class _CameraReq(BaseModel):
    camera_id: str
    source_node: str
    sink: str = "v4l2loopback"
    background_blur: float = 0.0
    lut: str | None = None
    auto_frame: bool = False
    exposure: float = 0.0
    white_balance_k: int = 5600


class _UsbPublishReq(BaseModel):
    bus_id: str
    host_node: str
    vid_pid: str
    product: str


class _UsbAttachReq(BaseModel):
    bus_id: str
    client_node: str


def build_peripheral_mesh_router(engine: PeripheralMeshEngine | None = None) -> APIRouter:
    """Build `/api/v1/peripheral-mesh/*` FastAPI router."""
    mesh = engine or PeripheralMeshEngine()
    router = APIRouter(prefix="/api/v1/peripheral-mesh", tags=["peripheral-mesh"])

    @router.post("/input/screen")
    def api_register_screen(payload: _NodeScreenReq = Body(...)) -> dict[str, Any]:
        try:
            return mesh.register_node_screen(
                payload.node_id, width=payload.width, height=payload.height
            )
        except PeripheralMeshError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.post("/input/edge")
    def api_link_edge(payload: _EdgeLinkReq = Body(...)) -> dict[str, Any]:
        try:
            return mesh.link_edge(payload.from_node, payload.edge, payload.to_node)
        except PeripheralMeshError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.post("/input/pointer")
    def api_step_pointer(payload: _PointerStepReq = Body(...)) -> dict[str, Any]:
        try:
            return mesh.step_pointer(payload.node_id, payload.x, payload.y)
        except PeripheralMeshError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.post("/clipboard")
    def api_push_clipboard(payload: _ClipboardPushReq = Body(...)) -> dict[str, Any]:
        try:
            return mesh.push_clipboard(
                source_node=payload.source_node,
                fmt=payload.fmt,
                content=payload.content,
                pinned=payload.pinned,
            )
        except PeripheralMeshError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.get("/clipboard")
    def api_query_clipboard(query: str = "", pinned_only: bool = False) -> dict[str, Any]:
        return {"items": mesh.query_clipboard(query=query, pinned_only=pinned_only)}

    @router.post("/camera/configure")
    def api_configure_camera(payload: _CameraReq = Body(...)) -> dict[str, Any]:
        try:
            return mesh.configure_camera_pipeline(**payload.model_dump())
        except PeripheralMeshError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.post("/usb/publish")
    def api_usb_publish(payload: _UsbPublishReq = Body(...)) -> dict[str, Any]:
        return mesh.publish_usb_device(
            payload.bus_id,
            host_node=payload.host_node,
            vid_pid=payload.vid_pid,
            product=payload.product,
        )

    @router.post("/usb/attach")
    def api_usb_attach(payload: _UsbAttachReq = Body(...)) -> dict[str, Any]:
        try:
            return mesh.attach_usb_device(payload.bus_id, client_node=payload.client_node)
        except PeripheralMeshError as err:
            raise HTTPException(status_code=409, detail=str(err)) from err

    return router
