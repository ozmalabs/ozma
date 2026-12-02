# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Typed Python controller client forwarding parity commands to a canonical Rust `ozma-node`."""

from __future__ import annotations

from typing import Any, Mapping

import httpx


class NodeParityClient:
    """Async HTTP+Bearer client for ``/api/v1/node/parity/*`` on a Rust ``ozma-node``."""

    def __init__(
        self,
        base_url: str,
        *,
        api_token: str | None = None,
        timeout_sec: float = 10.0,
        transport: httpx.AsyncBaseTransport | None = None,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.api_token = api_token
        self.timeout_sec = timeout_sec
        self._transport = transport

    def _headers(self) -> dict[str, str]:
        headers = {"Content-Type": "application/json"}
        if self.api_token:
            headers["Authorization"] = f"Bearer {self.api_token}"
        return headers

    async def _post(self, path: str, payload: Mapping[str, Any]) -> dict[str, Any]:
        async with httpx.AsyncClient(
            base_url=self.base_url,
            timeout=self.timeout_sec,
            transport=self._transport,
        ) as client:
            resp = await client.post(path, json=dict(payload), headers=self._headers())
            resp.raise_for_status()
            return dict(resp.json())

    async def _get(self, path: str) -> dict[str, Any]:
        async with httpx.AsyncClient(
            base_url=self.base_url,
            timeout=self.timeout_sec,
            transport=self._transport,
        ) as client:
            resp = await client.get(path, headers=self._headers())
            resp.raise_for_status()
            return dict(resp.json())

    async def capabilities(self) -> dict[str, Any]:
        return await self._get("/api/v1/node/parity/capabilities")

    async def dispatch_trigger(self, event: Mapping[str, Any]) -> dict[str, Any]:
        return await self._post("/api/v1/node/parity/triggers/dispatch", event)

    async def snap_window(
        self,
        *,
        backend: str,
        x: int,
        y: int,
        w: int,
        h: int,
        target: str = "",
        dry_run: bool = False,
    ) -> dict[str, Any]:
        return await self._post(
            "/api/v1/node/parity/spatial/snap",
            {"backend": backend, "x": x, "y": y, "w": w, "h": h, "target": target, "dry_run": dry_run},
        )

    async def set_brightness(
        self, display_id: str, brightness: int, *, backend: str = "linux_ddc", dry_run: bool = False
    ) -> dict[str, Any]:
        return await self._post(
            "/api/v1/node/parity/spatial/brightness",
            {"display_id": display_id, "brightness": brightness, "backend": backend, "dry_run": dry_run},
        )

    async def set_audio_crosspoint(
        self, source_id: str, sink_id: str, *, gain_db: float = 0.0, muted: bool = False
    ) -> dict[str, Any]:
        return await self._post(
            "/api/v1/node/parity/audio/crosspoint",
            {"source_id": source_id, "sink_id": sink_id, "gain_db": gain_db, "muted": muted},
        )

    async def analyze_storage(
        self, root_path: str, *, visualization: str = "treemap"
    ) -> dict[str, Any]:
        return await self._post(
            "/api/v1/node/parity/storage/analyze",
            {"root_path": root_path, "visualization": visualization},
        )

    async def evaluate_ztna(self, payload: Mapping[str, Any]) -> dict[str, Any]:
        return await self._post("/api/v1/node/parity/ztna/evaluate", payload)

    async def rgb_graph_drivers(self) -> dict[str, Any]:
        return await self._get("/api/v1/node/rgb/graph/drivers")

    async def rgb_graph_devices(self) -> dict[str, Any]:
        return await self._get("/api/v1/node/rgb/graph/devices")

    async def rgb_graph_upsert_device(self, device: Mapping[str, Any]) -> dict[str, Any]:
        return await self._post("/api/v1/node/rgb/graph/devices", device)

    async def rgb_graph_layout(self) -> dict[str, Any]:
        return await self._get("/api/v1/node/rgb/graph/layout")

    async def rgb_graph_set_layout(self, layout: Mapping[str, Any]) -> dict[str, Any]:
        return await self._post("/api/v1/node/rgb/graph/layout", layout)

    async def rgb_graph_effect(self) -> dict[str, Any]:
        return await self._get("/api/v1/node/rgb/graph/effect")

    async def rgb_graph_set_effect(self, effect: Mapping[str, Any]) -> dict[str, Any]:
        return await self._post("/api/v1/node/rgb/graph/effect", effect)

    async def rgb_graph_frame(self) -> dict[str, Any]:
        return await self._get("/api/v1/node/rgb/graph/frame")
