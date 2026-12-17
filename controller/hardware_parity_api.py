# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""FastAPI router for Phase 1 hardware/control parity (AHK, Ambilight, SignalRGB, Twinkle, Cooling)."""

from __future__ import annotations

import ipaddress
import json
import urllib.error
from urllib.parse import urlsplit
from typing import Any

from fastapi import APIRouter, Body, HTTPException, Request
from pydantic import BaseModel, Field

from ambilight import (
    encode_adalight_packet,
    encode_wled_warls_packet,
    evaluate_signalrgb_canvas,
    sample_ambilight_perimeter,
)
from cooling_control import evaluate_fan_curve
from display_importers.registry import import_source
from macro_rules import MacroRuleError, parse_ahk_script
from node_parity_client import NodeParityClient
from twinkle_ddc import resolve_scheduled_brightness


class _CoreNodeParityClient:
    """Run parity JSON calls through a registered node's scoped core handle."""

    def __init__(self, state: Any, node_id: str) -> None:
        self._state = state
        self._node_id = node_id

    async def _request(
        self, method: str, path: str, payload: dict | None = None
    ) -> dict[str, Any]:
        gateway = getattr(self._state, "core_node_gateway_request", None)
        if gateway is None:
            raise HTTPException(503, "Core node gateway is unavailable")
        body = (
            json.dumps(payload, separators=(",", ":")).encode()
            if payload is not None
            else None
        )
        headers = {"Content-Type": "application/json"} if body is not None else None
        try:
            raw = await gateway(
                self._node_id,
                method,
                path,
                path_prefix=path,
                purpose="hardware-parity",
                timeout=10.0,
                body=body,
                headers=headers,
            )
        except urllib.error.HTTPError as error:
            status = 502 if error.code in (401, 403) else error.code
            raise HTTPException(status, "Node parity request failed") from error
        except Exception as error:
            raise HTTPException(502, "Node parity request failed") from error
        try:
            result = json.loads(raw)
        except (ValueError, UnicodeDecodeError) as error:
            raise HTTPException(502, "Node returned invalid parity JSON") from error
        if not isinstance(result, dict):
            raise HTTPException(502, "Node returned invalid parity JSON")
        return result

    async def _get(self, path: str) -> dict[str, Any]:
        return await self._request("GET", path)

    async def _post(self, path: str, payload: dict[str, Any]) -> dict[str, Any]:
        return await self._request("POST", path, payload)

    async def analyze_storage(
        self, root_path: str, *, visualization: str = "treemap"
    ) -> dict[str, Any]:
        return await self._post(
            "/api/v1/node/parity/storage/analyze",
            {"root_path": root_path, "visualization": visualization},
        )

    async def dispatch_trigger(self, event: dict[str, Any]) -> dict[str, Any]:
        return await self._post("/api/v1/node/parity/triggers/dispatch", event)

    async def rgb_graph_drivers(self) -> dict[str, Any]:
        return await self._get("/api/v1/node/rgb/graph/drivers")

    async def rgb_graph_layout(self) -> dict[str, Any]:
        return await self._get("/api/v1/node/rgb/graph/layout")

    async def rgb_graph_set_layout(self, payload: dict[str, Any]) -> dict[str, Any]:
        return await self._post("/api/v1/node/rgb/graph/layout", payload)

    async def rgb_graph_set_effect(self, payload: dict[str, Any]) -> dict[str, Any]:
        return await self._post("/api/v1/node/rgb/graph/effect", payload)

    async def rgb_graph_frame(self) -> dict[str, Any]:
        return await self._get("/api/v1/node/rgb/graph/frame")


def _normalized_host(host: str) -> str:
    if "%" in host:
        raise ValueError("scoped IP literals are not valid node API hosts")
    try:
        return ipaddress.ip_address(host).compressed.lower()
    except ValueError:
        return host.rstrip(".").lower()


class _AhkImportRequest(BaseModel):
    script: str


class _AmbilightSampleRequest(BaseModel):
    pixels: list[list[tuple[int, int, int]]]
    top_leds: int = 8
    right_leds: int = 4
    bottom_leds: int = 8
    left_leds: int = 4
    protocol: str = "wled"


class _SignalRgbRequest(BaseModel):
    devices: list[dict[str, Any]] = Field(default_factory=list)
    canvas_w: float = 100.0
    canvas_h: float = 100.0
    effect: str = "rainbow_wave"
    phase: float = 0.0


class _TwinkleRequest(BaseModel):
    schedule: list[dict[str, Any]] = Field(default_factory=list)
    current_hhmm: str = "12:00"
    idle_seconds: float = 0.0
    idle_timeout_sec: float = 0.0
    idle_dim_percent: int = 20
    monitor_offsets: dict[str, int] = Field(default_factory=dict)


class _CoolingRequest(BaseModel):
    points: list[tuple[float, float]]
    sensor_temps_c: list[float]
    prev_duty_pct: float | None = None
    prev_temp_c: float | None = None
    hysteresis_c: float = 2.0
    max_step_up_pct: float = 100.0
    max_step_down_pct: float = 100.0
    zero_rpm_below_c: float | None = None
    aggregation: str = "max"


class _NodeStorageAnalyzeRequest(BaseModel):
    node_url: str
    api_token: str | None = None
    root_path: str = "."
    visualization: str = "treemap"


class _NodeTriggerDispatchRequest(BaseModel):
    node_url: str
    api_token: str | None = None
    event: dict[str, Any] = Field(default_factory=dict)


class _NodeRgbGraphTarget(BaseModel):
    node_url: str
    api_token: str | None = None


class _NodeRgbGraphPayloadRequest(_NodeRgbGraphTarget):
    payload: dict[str, Any] = Field(default_factory=dict)


class _SignalRgbGraphImportRequest(BaseModel):
    name: str = "layout.signalrgb"
    content: str
    node_url: str | None = None
    api_token: str | None = None


def build_hardware_parity_router(state: Any = None, authorize_node: Any = None) -> APIRouter:
    """Build `/api/v1/hardware-parity/*` router."""
    router = APIRouter(prefix="/api/v1/hardware-parity", tags=["hardware-parity"])

    def node_client(node_url: str, api_token: str | None = None, request: Request | None = None):
        if getattr(state, "core_node_http", None) is None:
            return NodeParityClient(node_url, api_token=api_token)
        try:
            parsed = urlsplit(node_url)
            port = parsed.port
            host = parsed.hostname
            if (
                parsed.scheme != "http"
                or not host
                or port is None
                or parsed.username is not None
                or parsed.password is not None
                or parsed.path not in ("", "/")
                or parsed.query
                or parsed.fragment
            ):
                raise ValueError("node_url must be a plain registered HTTP origin")
            normalized = _normalized_host(host)
        except ValueError as error:
            raise HTTPException(
                400, "node_url must be a plain registered HTTP origin"
            ) from error
        matches = [
            node.id
            for node in getattr(state, "nodes", {}).values()
            if getattr(node, "api_port", None) == port
            and _safe_node_host(getattr(node, "host", "")) == normalized
        ]
        if not matches:
            raise HTTPException(404, "node_url does not match a registered node")
        if len(matches) != 1:
            raise HTTPException(409, "node_url matches multiple registered nodes")
        if authorize_node is not None:
            if request is None:
                raise HTTPException(500, "Request context is unavailable")
            authorize_node(request, matches[0])
        # api_token remains accepted for rollback clients, but never enters
        # the capability process's request headers or gateway arguments.
        return _CoreNodeParityClient(state, matches[0])

    def _safe_node_host(host: str) -> str:
        try:
            return _normalized_host(host)
        except (TypeError, ValueError):
            return ""

    @router.post("/ahk/import")
    def api_ahk_import(payload: _AhkImportRequest = Body(...)) -> dict[str, Any]:
        try:
            res = parse_ahk_script(payload.script)
        except MacroRuleError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err
        return {
            "hotkeys": [vars(h) for h in res.hotkeys],
            "hotstrings": [vars(hs) for hs in res.hotstrings],
            "warnings": res.warnings,
        }

    @router.post("/ambilight/sample")
    def api_ambilight_sample(payload: _AmbilightSampleRequest = Body(...)) -> dict[str, Any]:
        leds = sample_ambilight_perimeter(
            payload.pixels,
            top_leds=payload.top_leds,
            right_leds=payload.right_leds,
            bottom_leds=payload.bottom_leds,
            left_leds=payload.left_leds,
        )
        pkt = (
            encode_adalight_packet(leds)
            if payload.protocol == "adalight"
            else encode_wled_warls_packet(leds)
        )
        return {"leds": [list(c) for c in leds], "packet_hex": pkt.hex()}

    @router.post("/signalrgb/evaluate")
    def api_signalrgb_eval(payload: _SignalRgbRequest = Body(...)) -> dict[str, Any]:
        colors = evaluate_signalrgb_canvas(
            payload.devices,
            canvas_w=payload.canvas_w,
            canvas_h=payload.canvas_h,
            effect=payload.effect,
            phase=payload.phase,
        )
        return {"devices": {k: [list(c) for c in v] for k, v in colors.items()}}

    @router.post("/twinkle/brightness")
    def api_twinkle_brightness(payload: _TwinkleRequest = Body(...)) -> dict[str, Any]:
        try:
            return resolve_scheduled_brightness(
                payload.schedule,
                payload.current_hhmm,
                idle_seconds=payload.idle_seconds,
                idle_timeout_sec=payload.idle_timeout_sec,
                idle_dim_percent=payload.idle_dim_percent,
                monitor_offsets=payload.monitor_offsets,
            )
        except ValueError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.post("/cooling/evaluate")
    def api_cooling_evaluate(payload: _CoolingRequest = Body(...)) -> dict[str, Any]:
        try:
            return evaluate_fan_curve(
                payload.points,
                payload.sensor_temps_c,
                prev_duty_pct=payload.prev_duty_pct,
                prev_temp_c=payload.prev_temp_c,
                hysteresis_c=payload.hysteresis_c,
                max_step_up_pct=payload.max_step_up_pct,
                max_step_down_pct=payload.max_step_down_pct,
                zero_rpm_below_c=payload.zero_rpm_below_c,
                aggregation=payload.aggregation,
            )
        except ValueError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.post("/node/storage/analyze")
    async def api_node_storage_analyze(request: Request, payload: _NodeStorageAnalyzeRequest = Body(...)) -> dict[str, Any]:
        client = node_client(payload.node_url, payload.api_token, request)
        return await client.analyze_storage(
            payload.root_path, visualization=payload.visualization
        )

    @router.post("/node/triggers/dispatch")
    async def api_node_trigger_dispatch(request: Request, payload: _NodeTriggerDispatchRequest = Body(...)) -> dict[str, Any]:
        client = node_client(payload.node_url, payload.api_token, request)
        return await client.dispatch_trigger(payload.event)

    @router.post("/node/rgb/graph/drivers")
    async def api_node_rgb_drivers(request: Request, payload: _NodeRgbGraphTarget = Body(...)) -> dict[str, Any]:
        client = node_client(payload.node_url, payload.api_token, request)
        return await client.rgb_graph_drivers()

    @router.post("/node/rgb/graph/layout/get")
    async def api_node_rgb_layout_get(request: Request, payload: _NodeRgbGraphTarget = Body(...)) -> dict[str, Any]:
        client = node_client(payload.node_url, payload.api_token, request)
        return await client.rgb_graph_layout()

    @router.post("/node/rgb/graph/layout")
    async def api_node_rgb_layout_set(request: Request, payload: _NodeRgbGraphPayloadRequest = Body(...)) -> dict[str, Any]:
        client = node_client(payload.node_url, payload.api_token, request)
        return await client.rgb_graph_set_layout(payload.payload)

    @router.post("/node/rgb/graph/effect")
    async def api_node_rgb_effect_set(request: Request, payload: _NodeRgbGraphPayloadRequest = Body(...)) -> dict[str, Any]:
        client = node_client(payload.node_url, payload.api_token, request)
        return await client.rgb_graph_set_effect(payload.payload)

    @router.post("/node/rgb/graph/frame")
    async def api_node_rgb_frame(request: Request, payload: _NodeRgbGraphTarget = Body(...)) -> dict[str, Any]:
        client = node_client(payload.node_url, payload.api_token, request)
        return await client.rgb_graph_frame()

    @router.post("/node/rgb/graph/import")
    async def api_node_rgb_import(request: Request, payload: _SignalRgbGraphImportRequest = Body(...)) -> dict[str, Any]:
        imported = import_source(
            payload.name,
            payload.content.encode("utf-8"),
            format="signalrgb",
        )
        ext = imported.extensions.get("signalrgb", {})
        rgb_graph = ext.get("rgb_graph", {})
        applied: dict[str, Any] = {}
        if payload.node_url:
            client = node_client(payload.node_url, payload.api_token, request)
            if "layout" in rgb_graph:
                applied["layout"] = await client.rgb_graph_set_layout(rgb_graph["layout"])
            if "effect" in rgb_graph:
                applied["effect"] = await client.rgb_graph_set_effect(rgb_graph["effect"])
        return {
            "format": imported.format,
            "lossless": imported.lossless,
            "rgb_graph": rgb_graph,
            "applied": applied,
        }

    return router
