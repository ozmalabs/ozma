# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Drive the controller's normal Setup routes against the Rust loopback fixture."""

import json
import os
import socket
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / path) for path in ("controller", "tests/unit/controller", "ozmalib/py")]

import httpx
import mesh_network
from test_node_api_token_proxy import NODE_ID, TOKEN, _build_app, _client


def start(port, scratch):
    os.environ["OZMA_NODE_TOKEN_STORE"] = str(scratch / "node_tokens.json")
    mesh_network.CONFIG_PATH = scratch / "mesh_network.json"
    app, state = _build_app(port, scratch, node_token=TOKEN)
    base = f"/api/v1/nodes/{NODE_ID}"
    choices = dict(source="controller", control=True, audio=False, microphone=False,
                   clipboard=False, ttl_seconds=600,
                   quality={"max_fps": 30, "max_bitrate_kbps": 2000})
    with _client(app) as client:
        def review():
            preview = client.post(base + "/setup-plans", json=choices).raise_for_status().json()
            assert preview["browser"]
            plan = preview["plan"]
            assert plan["required_grants"] == ["view", "control"]
            route, = plan["alternatives"]
            assert route["target"]["resource_id"] == NODE_ID
            return f"{base}/setup-plans/{plan['plan_id']}/accept", {"alternative_id": route["id"]}

        url, selection = review()
        with socket.socket() as unused:
            unused.bind(("127.0.0.1", 0))
            state.nodes[NODE_ID].api_port = unused.getsockname()[1]
            stale = client.post(url, json=selection)
        assert stale.status_code == 409
        assert stale.json()["details"]["residuals"][0]["requirement"] == "plan"
        state.nodes[NODE_ID].api_port = port

        url, selection = review()
        first = client.post(url, json=selection).raise_for_status().json()
        retry = client.post(url, json=selection).raise_for_status().json()
        sid = first["session"]["id"]
        for result in (first, retry):
            assert result["session"]["id"] == sid
            assert result["session"]["state"] == "pending_consent"
            assert "offer" not in result

        session = f"{base}/sessions/{sid}"
        denied = client.post(session + "/start", json={})
        assert 400 <= denied.status_code < 500 and "offer" not in denied.json()
        origin = f"http://127.0.0.1:{port}"
        with httpx.Client(trust_env=False) as local:
            local.post(f"{origin}/api/v1/local/consent/{sid}/approve",
                       headers={"Origin": origin}).raise_for_status()
        current = client.get(session).raise_for_status().json()
        assert current["session"]["state"] == "preparing"
        started = client.post(session + "/start", json={}).raise_for_status().json()
        assert started["browser_certificate"]
        assert started["offer"]["session_id"] == sid
        return started["offer"]


if __name__ == "__main__":
    with TemporaryDirectory() as tmp:
        print(json.dumps(start(int(sys.argv[1]), Path(tmp))))
