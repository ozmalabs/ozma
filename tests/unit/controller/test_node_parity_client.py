# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Tests for NodeParityClient forwarding controller parity calls to Rust ozma-node."""

from __future__ import annotations

import json
import sys
from pathlib import Path

import httpx
import pytest

_CONTROLLER_DIR = Path(__file__).resolve().parents[3] / "controller"
if str(_CONTROLLER_DIR) not in sys.path:
    sys.path.insert(0, str(_CONTROLLER_DIR))

from node_parity_client import NodeParityClient  # noqa: E402


@pytest.mark.asyncio
async def test_node_parity_client_forwards_with_bearer_auth() -> None:
    seen: list[tuple[str, str, str, dict]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content.decode()) if request.content else {}
        seen.append((request.method, request.url.path, request.headers.get("authorization", ""), body))
        if request.url.path.endswith("/capabilities"):
            return httpx.Response(200, json={"node_runtime": "rust"})
        return httpx.Response(200, json={"ok": True, "path": request.url.path})

    client = NodeParityClient(
        "http://10.200.1.2:9000",
        api_token="secret-token",
        transport=httpx.MockTransport(handler),
    )

    caps = await client.capabilities()
    assert caps["node_runtime"] == "rust"

    snap = await client.snap_window(backend="linux_sway", x=0, y=0, w=960, h=1080, target="code", dry_run=True)
    assert snap["ok"] is True

    audio = await client.set_audio_crosspoint("mic", "stream", gain_db=-3.0)
    assert audio["ok"] is True

    storage = await client.analyze_storage("/data", visualization="sunburst")
    assert storage["ok"] is True
    assert seen[-1][3] == {"root_path": "/data", "visualization": "sunburst"}

    assert all(auth == "Bearer secret-token" for _, _, auth, _ in seen)
    assert [path for _, path, _, _ in seen] == [
        "/api/v1/node/parity/capabilities",
        "/api/v1/node/parity/spatial/snap",
        "/api/v1/node/parity/audio/crosspoint",
        "/api/v1/node/parity/storage/analyze",
    ]
