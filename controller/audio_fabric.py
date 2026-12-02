# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Pillar 3: Unified Audio & Multi-Room Fabric.

Delivers intent parity with VoiceMeeter, VB-Audio Matrix, and Sonos:
- Arbitrary N x N audio matrix cross-points (physical/virtual/network sources -> buses/sinks)
- Per-bus DSP chains (parametric EQ, compressor, noise gate, room-correction delay)
- Synchronized multi-room speaker groups with per-room clock/delay alignment & group volume
"""

from __future__ import annotations

import math
from typing import Any, Mapping

from fastapi import APIRouter, Body, HTTPException
from pydantic import BaseModel, Field


class AudioFabricError(ValueError):
    """Raised when an audio matrix route, DSP chain, or room group is invalid."""


def db_to_linear(db: float) -> float:
    """Convert dB gain to linear amplitude multiplier."""
    if db <= -96.0:
        return 0.0
    return round(math.pow(10.0, db / 20.0), 6)


class AudioMatrixEngine:
    """N x N audio matrix, per-bus DSP, and multi-room sync controller."""

    def __init__(self) -> None:
        self._crosspoints: dict[tuple[str, str], dict[str, Any]] = {}
        self._bus_dsp: dict[str, dict[str, Any]] = {}
        self._room_groups: dict[str, dict[str, Any]] = {}

    def set_crosspoint(
        self,
        source_id: str,
        sink_id: str,
        *,
        gain_db: float = 0.0,
        muted: bool = False,
        channels: list[int] | None = None,
    ) -> dict[str, Any]:
        src = str(source_id).strip()
        dst = str(sink_id).strip()
        if not src or not dst:
            raise AudioFabricError("`source_id` and `sink_id` are required")
        gain = float(gain_db)
        if not math.isfinite(gain) or gain < -120.0 or gain > 24.0:
            raise AudioFabricError("`gain_db` must be between -120.0 and +24.0 dB")
        entry = {
            "source_id": src,
            "sink_id": dst,
            "gain_db": gain,
            "linear_gain": 0.0 if muted else db_to_linear(gain),
            "muted": bool(muted),
            "channels": list(channels) if channels is not None else [0, 1],
        }
        self._crosspoints[(src, dst)] = entry
        return entry

    def set_bus_dsp(
        self,
        bus_id: str,
        *,
        eq_bands: list[Mapping[str, Any]] | None = None,
        compressor: Mapping[str, Any] | None = None,
        noise_gate_db: float | None = None,
        delay_ms: float = 0.0,
    ) -> dict[str, Any]:
        bid = str(bus_id).strip()
        if not bid:
            raise AudioFabricError("`bus_id` is required")
        delay = float(delay_ms)
        if not math.isfinite(delay) or delay < 0.0 or delay > 500.0:
            raise AudioFabricError("`delay_ms` must be between 0.0 and 500.0 ms")
        dsp = {
            "bus_id": bid,
            "eq_bands": [dict(b) for b in (eq_bands or [])],
            "compressor": dict(compressor) if compressor else None,
            "noise_gate_db": float(noise_gate_db) if noise_gate_db is not None else None,
            "delay_ms": delay,
        }
        self._bus_dsp[bid] = dsp
        return dsp

    def upsert_room_group(
        self,
        group_id: str,
        *,
        master_node: str,
        members: list[Mapping[str, Any]],
        group_volume: float = 1.0,
    ) -> dict[str, Any]:
        gid = str(group_id).strip()
        if not gid or not str(master_node).strip():
            raise AudioFabricError("`group_id` and `master_node` are required")
        vol = max(0.0, min(1.0, float(group_volume)))
        normalized_members: list[dict[str, Any]] = []
        for m in members:
            node_id = str(m.get("node_id") or "").strip()
            if not node_id:
                raise AudioFabricError("every room group member needs `node_id`")
            trim = max(0.0, min(1.5, float(m.get("trim", 1.0))))
            offset_ms = float(m.get("clock_offset_ms", 0.0))
            normalized_members.append(
                {
                    "node_id": node_id,
                    "trim": trim,
                    "effective_volume": round(vol * trim, 4),
                    "clock_offset_ms": round(offset_ms, 3),
                }
            )
        group = {
            "group_id": gid,
            "master_node": str(master_node).strip(),
            "group_volume": vol,
            "members": normalized_members,
        }
        self._room_groups[gid] = group
        return group

    def snapshot(self) -> dict[str, Any]:
        return {
            "crosspoints": list(self._crosspoints.values()),
            "bus_dsp": list(self._bus_dsp.values()),
            "room_groups": list(self._room_groups.values()),
        }


def register_audio_handlers(fabric: Any, engine: AudioMatrixEngine | None = None) -> AudioMatrixEngine:
    """Bind ``audio.route`` and ``audio.volume`` handlers onto a ``TriggerFabric``."""
    audio_engine = engine or AudioMatrixEngine()

    def _on_route(params: dict[str, Any]) -> dict[str, Any]:
        return audio_engine.set_crosspoint(
            str(params.get("source_id", "mic-1")),
            str(params.get("sink_id", "bus-stream")),
            gain_db=float(params.get("gain_db", 0.0)),
            muted=bool(params.get("muted", False)),
        )

    def _on_volume(params: dict[str, Any]) -> dict[str, Any]:
        level = float(params.get("level", 100.0))
        gain_db = -96.0 if level <= 0.0 else round(20.0 * math.log10(max(0.01, level / 100.0)), 2)
        return audio_engine.set_crosspoint(
            str(params.get("source_id", params.get("bus", "mic"))),
            str(params.get("sink_id", "master")),
            gain_db=gain_db,
        )

    fabric.register_handler("audio.route", _on_route)
    fabric.register_handler("audio.volume", _on_volume)
    return audio_engine


class _CrosspointRequest(BaseModel):
    source_id: str
    sink_id: str
    gain_db: float = 0.0
    muted: bool = False
    channels: list[int] | None = None


class _BusDspRequest(BaseModel):
    bus_id: str
    eq_bands: list[dict[str, Any]] = Field(default_factory=list)
    compressor: dict[str, Any] | None = None
    noise_gate_db: float | None = None
    delay_ms: float = 0.0


class _RoomGroupRequest(BaseModel):
    group_id: str
    master_node: str
    members: list[dict[str, Any]] = Field(default_factory=list)
    group_volume: float = 1.0


def build_audio_fabric_router(engine: AudioMatrixEngine | None = None) -> APIRouter:
    """Build `/api/v1/audio-fabric/*` FastAPI router."""
    audio_engine = engine or AudioMatrixEngine()
    router = APIRouter(prefix="/api/v1/audio-fabric", tags=["audio-fabric"])

    @router.get("/snapshot")
    def get_snapshot() -> dict[str, Any]:
        return audio_engine.snapshot()

    @router.post("/matrix/crosspoint")
    def api_set_crosspoint(payload: _CrosspointRequest = Body(...)) -> dict[str, Any]:
        try:
            return audio_engine.set_crosspoint(
                payload.source_id,
                payload.sink_id,
                gain_db=payload.gain_db,
                muted=payload.muted,
                channels=payload.channels,
            )
        except AudioFabricError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.post("/dsp/bus")
    def api_set_bus_dsp(payload: _BusDspRequest = Body(...)) -> dict[str, Any]:
        try:
            return audio_engine.set_bus_dsp(
                payload.bus_id,
                eq_bands=payload.eq_bands,
                compressor=payload.compressor,
                noise_gate_db=payload.noise_gate_db,
                delay_ms=payload.delay_ms,
            )
        except AudioFabricError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    @router.post("/rooms/group")
    def api_upsert_room_group(payload: _RoomGroupRequest = Body(...)) -> dict[str, Any]:
        try:
            return audio_engine.upsert_room_group(
                payload.group_id,
                master_node=payload.master_node,
                members=payload.members,
                group_volume=payload.group_volume,
            )
        except AudioFabricError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    return router
