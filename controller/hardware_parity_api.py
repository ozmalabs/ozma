# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""FastAPI router for Phase 1 hardware/control parity (AHK, Ambilight, SignalRGB, Twinkle, Cooling)."""

from __future__ import annotations

from typing import Any

from fastapi import APIRouter, Body, HTTPException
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


def build_hardware_parity_router() -> APIRouter:
    """Build `/api/v1/hardware-parity/*` router."""
    router = APIRouter(prefix="/api/v1/hardware-parity", tags=["hardware-parity"])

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
    async def api_node_storage_analyze(payload: _NodeStorageAnalyzeRequest = Body(...)) -> dict[str, Any]:
        client = NodeParityClient(payload.node_url, api_token=payload.api_token)
        return await client.analyze_storage(
            payload.root_path, visualization=payload.visualization
        )

    @router.post("/node/triggers/dispatch")
    async def api_node_trigger_dispatch(payload: _NodeTriggerDispatchRequest = Body(...)) -> dict[str, Any]:
        client = NodeParityClient(payload.node_url, api_token=payload.api_token)
        return await client.dispatch_trigger(payload.event)

    @router.post("/node/rgb/graph/drivers")
    async def api_node_rgb_drivers(payload: _NodeRgbGraphTarget = Body(...)) -> dict[str, Any]:
        client = NodeParityClient(payload.node_url, api_token=payload.api_token)
        return await client.rgb_graph_drivers()

    @router.post("/node/rgb/graph/layout/get")
    async def api_node_rgb_layout_get(payload: _NodeRgbGraphTarget = Body(...)) -> dict[str, Any]:
        client = NodeParityClient(payload.node_url, api_token=payload.api_token)
        return await client.rgb_graph_layout()

    @router.post("/node/rgb/graph/layout")
    async def api_node_rgb_layout_set(payload: _NodeRgbGraphPayloadRequest = Body(...)) -> dict[str, Any]:
        client = NodeParityClient(payload.node_url, api_token=payload.api_token)
        return await client.rgb_graph_set_layout(payload.payload)

    @router.post("/node/rgb/graph/effect")
    async def api_node_rgb_effect_set(payload: _NodeRgbGraphPayloadRequest = Body(...)) -> dict[str, Any]:
        client = NodeParityClient(payload.node_url, api_token=payload.api_token)
        return await client.rgb_graph_set_effect(payload.payload)

    @router.post("/node/rgb/graph/frame")
    async def api_node_rgb_frame(payload: _NodeRgbGraphTarget = Body(...)) -> dict[str, Any]:
        client = NodeParityClient(payload.node_url, api_token=payload.api_token)
        return await client.rgb_graph_frame()

    @router.post("/node/rgb/graph/import")
    async def api_node_rgb_import(payload: _SignalRgbGraphImportRequest = Body(...)) -> dict[str, Any]:
        imported = import_source(
            payload.name,
            payload.content.encode("utf-8"),
            format="signalrgb",
        )
        ext = imported.extensions.get("signalrgb", {})
        rgb_graph = ext.get("rgb_graph", {})
        applied: dict[str, Any] = {}
        if payload.node_url:
            client = NodeParityClient(payload.node_url, api_token=payload.api_token)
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
