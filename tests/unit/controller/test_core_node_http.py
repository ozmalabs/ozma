# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException

import asyncio
import base64
import json
from types import SimpleNamespace

import pytest

from core_node_http import request
from agent_engine import AgentEngine
from controls import ControlManager
from mesh_intelligence import MeshIntelligence
from rgb_outputs import RGBOutputManager, RGBZone
from serial_console import SerialConsoleManager
from stream import StreamManager, _SoftNodeStream
from terminal_bridge import TerminalBridgeManager

pytestmark = pytest.mark.unit


async def test_node_http_encodes_request_and_decodes_response():
    seen = []

    async def call(method, args):
        seen.append((method, args))
        return {
            "status": 201,
            "headers": [["Content-Type", "application/json"]],
            "body_b64": base64.b64encode(b'{"accepted":true}').decode("ascii"),
        }

    response = await request(
        call,
        "node-1",
        "POST",
        "/agent/metrics",
        headers={"Content-Type": "application/json"},
        body=b'{"sample":1}',
    )

    assert seen == [("nodes.http", {
        "node_id": "node-1",
        "method": "POST",
        "path": "/agent/metrics",
        "port": "api",
        "headers": [["Content-Type", "application/json"]],
        "body_b64": base64.b64encode(b'{"sample":1}').decode("ascii"),
    })]
    assert response.status_code == 201
    assert response.headers == {"content-type": "application/json"}
    assert response.json() == {"accepted": True}


async def test_node_http_supports_the_agent_service_port():
    seen = []

    async def call(method, args):
        seen.append((method, args))
        return {
            "status": 200,
            "headers": [],
            "body_b64": base64.b64encode(b'{"windows":[]}').decode("ascii"),
        }

    response = await request(call, "node-1", "GET", "/ui/hints", port="agent")

    assert response.json() == {"windows": []}
    assert seen == [
        (
            "nodes.http",
            {
                "node_id": "node-1",
                "method": "GET",
                "path": "/ui/hints",
                "port": "agent",
                "headers": [],
            },
        )
    ]


async def test_session_init_uses_core_gateway_without_node_credential():
    from main import _send_node_session_init

    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=200, content=b"accept-record")

    state = SimpleNamespace(core_node_http=node_http)
    node = SimpleNamespace(id="node-1", host="192.0.2.1", api_port=7381)

    accepted = await _send_node_session_init(state, node, b"init-record")

    assert accepted == b"accept-record"
    assert calls == [
        (
            "node-1",
            "POST",
            "/session/init",
            {
                "headers": {"Content-Type": "application/octet-stream"},
                "body": b"init-record",
                "timeout": 5.0,
            },
        )
    ]


async def test_soft_node_stream_and_controls_use_core_gateways():
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=204, content=b"")

    async def gateway(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        entry.active = False
        return b"jpeg-frame"

    entry = _SoftNodeStream(
        "node-1",
        "192.0.2.1",
        7381,
        token="must-not-be-used",
        core_node_http=node_http,
        core_node_gateway_request=gateway,
    )
    entry.active = True
    await entry._pull_loop()
    assert entry._latest_jpeg == b"jpeg-frame"

    await entry.send_pointer(10, 20, 0)
    await entry.send_key("a", True)

    manager = StreamManager(SimpleNamespace(core_node_http=node_http, nodes={}))
    manager._captures["node-1"] = entry
    config = SimpleNamespace(codec="h264", to_dict=lambda: {"codec": "h264"})
    assert await manager.switch_codec("node-1", config) is True

    assert [call[:3] for call in calls] == [
        ("node-1", "GET", "/display/snapshot"),
        ("node-1", "POST", "/input/mouse"),
        ("node-1", "POST", "/input/key"),
        ("node-1", "POST", "/codec"),
    ]
    assert calls[0][3] == {
        "path_prefix": "/display/snapshot",
        "purpose": "soft-node-stream",
        "timeout": 3.0,
    }
    for call, body in zip(calls[1:], (
        b'{"x": 10, "y": 20, "button": 0, "action": "move"}',
        b'{"keycode": 30, "down": true}',
        b'{"codec": "h264"}',
    )):
        assert call[3]["headers"] == {"Content-Type": "application/json"}
        assert call[3]["body"] == body

    partial_core_entry = _SoftNodeStream(
        "node-2",
        "192.0.2.2",
        7381,
        token="must-not-be-used",
        core_node_gateway_request=gateway,
    )
    await partial_core_entry.send_pointer(1, 2, 0)
    await partial_core_entry.send_key("a", True)
    assert len(calls) == 4


@pytest.mark.parametrize("headers", [
    {"Authorization": "Bearer secret"},
    {"cookie": "session=secret"},
    {"X-Test": "ok\r\nAuthorization: Bearer secret"},
])
async def test_node_http_rejects_credential_and_injected_headers(headers):
    async def call(*_args):
        pytest.fail("invalid request reached the core")

    with pytest.raises(ValueError):
        await request(call, "node-1", "GET", "/status", headers=headers)


async def test_node_http_rejects_oversized_inline_body_and_absolute_url():
    async def call(*_args):
        pytest.fail("invalid request reached the core")

    with pytest.raises(ValueError, match="32 KiB"):
        await request(call, "node-1", "POST", "/data", body=b"x" * (32 * 1024 + 1))
    with pytest.raises(ValueError, match="absolute-path"):
        await request(call, "node-1", "GET", "http://127.0.0.1/status")


async def test_node_http_enforces_call_deadline():
    async def call(*_args):
        await asyncio.sleep(0.1)
        return {"status": 200}

    with pytest.raises(asyncio.TimeoutError):
        await request(call, "node-1", "GET", "/status", timeout=0.001)


async def test_mesh_intelligence_uses_core_gateway_for_node_reports():
    state = SimpleNamespace(nodes={"node-1": SimpleNamespace(
        id="node-1", api_port=7381, host="127.0.0.1")})
    calls = []
    documents = {
        "/node/status": {"host_surfaces": []},
        "/self": {"memory": {"rss_bytes": 10, "virtual_bytes": 20}, "uptime_seconds": 30},
        "/agent/metrics": {"cpu_usage": 25, "ram_used": 25, "ram_total": 100},
    }

    async def node_http(node_id, method, path, **_kwargs):
        calls.append((node_id, method, path))
        return SimpleNamespace(status_code=200, content=json.dumps(documents[path]).encode())

    state.core_node_http = node_http
    mesh = MeshIntelligence(state)
    await mesh._collect_mesh_state()

    assert calls == [
        ("node-1", "GET", "/node/status"),
        ("node-1", "GET", "/self"),
        ("node-1", "GET", "/agent/metrics"),
    ]
    report = mesh.get_mesh_state()[0]
    assert report["cpu_pct"] == 25
    assert report["mem_pct"] == 25


async def test_rgb_node_output_uses_core_gateway_in_capability_mode():
    state = SimpleNamespace(core_node_http=None, nodes={})
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=204)

    state.core_node_http = node_http
    manager = RGBOutputManager()
    manager.set_state(state)
    zone = RGBZone(id="node-n1", name="n1 LEDs", zone_type="node", node_id="n1")

    await manager._push_node(zone, (1, 2, 3), "solid")

    assert len(calls) == 1
    node_id, method, path, kwargs = calls[0]
    assert (node_id, method, path) == ("n1", "POST", "/rgb/set")
    assert kwargs["headers"] == {"Content-Type": "application/json"}
    assert json.loads(kwargs["body"]) == {"color": [1, 2, 3], "effect": "solid"}
    assert kwargs["timeout"] == 3.0


async def test_agent_hints_use_core_gateway_for_declared_api_port():
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=200, content=b'{"windows":[]}')

    engine = AgentEngine.__new__(AgentEngine)
    engine._state = SimpleNamespace(core_node_http=node_http)
    node = SimpleNamespace(id="node-1", host="192.0.2.1", api_port=7381)

    assert await engine._query_agent_hints(node, level=3) == {"windows": []}
    assert calls == [
        ("node-1", "GET", "/ui/hints?level=3", {"port": "api", "timeout": 2.0})
    ]


async def test_agent_hints_use_core_agent_port_when_api_port_is_missing():
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=200, content=b'{"windows":[]}')

    engine = AgentEngine.__new__(AgentEngine)
    engine._state = SimpleNamespace(core_node_http=node_http)
    node = SimpleNamespace(id="node-1", host="192.0.2.1", api_port=None)

    assert await engine._query_agent_hints(node, level=2) == {"windows": []}
    assert calls == [
        (
            "node-1",
            "GET",
            "/ui/hints?level=2",
            {"port": "agent", "timeout": 2.0},
        )
    ]


async def test_control_power_uses_core_gateway_in_capability_mode():
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=204)

    node = SimpleNamespace(id="node-1", audio_sink="sink-1", api_port=7381, host="192.0.2.1")
    manager = ControlManager.__new__(ControlManager)
    manager._state = SimpleNamespace(nodes={"node-1": node}, core_node_http=node_http)

    await manager._proxy_power("node-1", "suspend")

    assert len(calls) == 1
    node_id, method, path, kwargs = calls[0]
    assert (node_id, method, path) == ("node-1", "POST", "/power/suspend")
    assert kwargs["headers"] == {"Content-Type": "application/json"}
    assert kwargs["body"] == b"{}"


async def test_saved_audio_route_control_uses_core_gateway():
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=200, content=b'{"ok":true,"accepted":true}')

    node = SimpleNamespace(id="node-1", api_port=7381, host="192.0.2.1")
    manager = ControlManager.__new__(ControlManager)
    manager._state = SimpleNamespace(nodes={"node-1": node}, core_node_http=node_http)

    result = await manager._proxy_saved_route_control(
        "node-1", "route-1", "audio.route.enable", True
    )

    assert result["ok"] is True
    assert len(calls) == 1
    node_id, method, path, kwargs = calls[0]
    assert (node_id, method, path) == (
        "node-1", "POST", "/audio/routing-intent/route-1/controls"
    )
    assert json.loads(kwargs["body"]) == {"enabled": True}
    assert "Authorization" not in kwargs["headers"]


async def test_saved_audio_mix_bus_control_uses_core_gateway():
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=200, content=b'{"ok":true}')

    node = SimpleNamespace(id="node-1", api_port=7381, host="192.0.2.1")
    manager = ControlManager.__new__(ControlManager)
    manager._state = SimpleNamespace(nodes={"node-1": node}, core_node_http=node_http)

    result = await manager._proxy_saved_mix_bus_control(
        "node-1", "bus-1", "audio.mix_bus.master_gain", 0.5
    )

    assert result["ok"] is True
    assert len(calls) == 1
    node_id, method, path, kwargs = calls[0]
    assert (node_id, method, path) == (
        "node-1", "POST", "/audio/routing-intent/mix-buses/bus-1/controls"
    )
    assert json.loads(kwargs["body"]) == {"master_gain_millidb": -24000}


async def test_audio_media_command_uses_core_gateway():
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=200, content=b'{"ok":true}')

    node = SimpleNamespace(id="node-1", audio_sink="sink-1", api_port=7381, host="192.0.2.1")
    manager = ControlManager.__new__(ControlManager)
    manager._state = SimpleNamespace(nodes={"node-1": node}, core_node_http=node_http)

    result = await manager._proxy_media_command("node-1", "session-1", "play")

    assert result["ok"] is True
    assert len(calls) == 1
    node_id, method, path, kwargs = calls[0]
    assert (node_id, method, path) == ("node-1", "POST", "/audio/media/command")
    assert json.loads(kwargs["body"]) == {"session_id": "session-1", "action": "play"}


async def test_audio_media_seek_uses_core_gateway_for_lookup_and_effect():
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        if method == "GET":
            body = {
                "ok": True,
                "sessions": [{
                    "id": "session-1",
                    "capabilities": {"seek": True},
                    "timeline": {"min_seek_ms": 0, "max_seek_ms": 1000},
                }],
            }
        else:
            body = {"ok": True, "result": {"accepted": True}}
        return SimpleNamespace(status_code=200, content=json.dumps(body).encode())

    node = SimpleNamespace(id="node-1", audio_sink="sink-1", api_port=7381, host="192.0.2.1")
    manager = ControlManager.__new__(ControlManager)
    manager._state = SimpleNamespace(nodes={"node-1": node}, core_node_http=node_http)

    result = await manager._proxy_media_seek("node-1", "session-1", 0.5)

    assert result["ok"] is True
    assert [(call[1], call[2]) for call in calls] == [
        ("GET", "/audio/media/sessions"),
        ("POST", "/audio/media/seek"),
    ]
    assert json.loads(calls[1][3]["body"]) == {
        "session_id": "session-1", "requested_position_ms": 500
    }


async def test_gateway_request_opens_one_use_handle_and_revokes(monkeypatch):
    import aiohttp
    from core_node_http import gateway_request

    calls = []

    class Response:
        status = 200
        reason = "OK"
        headers = {}

        async def read(self):
            return b"serial bytes"

    class RequestContext:
        async def __aenter__(self):
            return Response()

        async def __aexit__(self, *_args):
            return False

    class Session:
        def __init__(self, **_kwargs):
            pass

        async def __aenter__(self):
            return self

        async def __aexit__(self, *_args):
            return False

        def request(self, method, url, **kwargs):
            calls.append(("http", method, url))
            assert kwargs == {"data": None, "headers": {}}
            return RequestContext()

    monkeypatch.setattr(aiohttp, "ClientSession", Session)

    async def call(method, args):
        calls.append(("core", method, args))
        if method == "nodes.credential.open":
            return {
                "handle": "handle-1",
                "gateway_url": "http://127.0.0.1:32000/n/handle-1",
                "expires_at_ms": 5000,
            }
        return {"revoked": True}

    body = await gateway_request(
        call,
        "node-1",
        "GET",
        "/serial/read?max=65536&since=9",
        path_prefix="/serial/read",
        purpose="serial-read",
        timeout=3.0,
    )

    assert body == b"serial bytes"
    assert calls[0] == ("core", "nodes.credential.open", {
        "node_id": "node-1",
        "methods": ["GET"],
        "path_prefix": "/serial/read",
        "ttl_ms": 4000,
        "max_uses": 1,
        "purpose": "serial-read",
    })
    assert calls[1] == (
        "http", "GET", "http://127.0.0.1:32000/n/handle-1/serial/read?max=65536&since=9"
    )
    assert calls[2] == ("core", "nodes.credential.revoke", {"handle": "handle-1"})


@pytest.mark.parametrize("headers", [
    {"Authorization": "Bearer secret"},
    {"Cookie": "session=secret"},
    {"X-Test": "ok\r\nAuthorization: Bearer secret"},
])
async def test_gateway_request_rejects_headers_before_opening_handle(headers):
    from core_node_http import gateway_request

    async def call(*_args):
        pytest.fail("invalid request opened a node credential handle")

    with pytest.raises(ValueError):
        await gateway_request(
            call, "node-1", "GET", "/serial/read",
            path_prefix="/serial/read", purpose="serial-read", headers=headers,
        )


@pytest.mark.parametrize("gateway_url", [
    "http://node.example:32000/n/handle-1",
    "http://[::1/n/handle-1",
    "http://127.0.0.1:not-a-port/n/handle-1",
])
async def test_gateway_request_revokes_handle_on_invalid_gateway_url(gateway_url):
    from core_node_http import gateway_request

    calls = []

    async def call(method, args):
        calls.append(method)
        if method == "nodes.credential.open":
            return {"handle": "handle-1", "gateway_url": gateway_url}
        assert method == "nodes.credential.revoke"
        assert args == {"handle": "handle-1"}

    with pytest.raises((RuntimeError, ValueError)):
        await gateway_request(
            call, "node-1", "GET", "/serial/read",
            path_prefix="/serial/read", purpose="serial-read",
        )
    assert calls == ["nodes.credential.open", "nodes.credential.revoke"]


async def test_serial_poll_uses_scoped_gateway_for_large_cursor_reads():
    node = SimpleNamespace(
        id="node-1", capabilities=["serial"], api_port=7381, host="192.0.2.1"
    )
    calls = []

    async def gateway_request(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        payload = {
            "encoding": "base64",
            "offset": 0,
            "next": 6,
            "bytes": 6,
            "data": base64.b64encode(b"ready\n").decode("ascii"),
        }
        return json.dumps(payload).encode("utf-8")

    state = SimpleNamespace(
        nodes={"node-1": node}, core_node_gateway_request=gateway_request
    )
    manager = SerialConsoleManager(state)

    await manager._poll_node_serial()

    assert calls == [(
        "node-1", "GET", "/serial/read?max=65536",
        {"path_prefix": "/serial/read", "purpose": "serial-read", "timeout": 3.0},
    )]
    console = manager._consoles["node-node-1-serial"]
    assert console.get_text() == "ready"


async def test_gateway_request_streams_post_body_without_credentials(monkeypatch):
    import aiohttp
    from core_node_http import gateway_request

    observed = {}

    class Response:
        status = 200
        reason = "OK"
        headers = {}

        async def read(self):
            return b'{"ok":true}'

    class RequestContext:
        async def __aenter__(self):
            return Response()

        async def __aexit__(self, *_args):
            return False

    class Session:
        def __init__(self, **_kwargs):
            pass

        async def __aenter__(self):
            return self

        async def __aexit__(self, *_args):
            return False

        def request(self, method, url, **kwargs):
            observed.update(method=method, url=url, **kwargs)
            return RequestContext()

    monkeypatch.setattr(aiohttp, "ClientSession", Session)

    async def call(method, args):
        if method == "nodes.credential.open":
            assert args["methods"] == ["POST"]
            return {
                "handle": "handle-2",
                "gateway_url": "http://127.0.0.1:32000/n/handle-2",
                "expires_at_ms": 5000,
            }
        return {"revoked": True}

    body = b'{"artwork":"large"}'
    result = await gateway_request(
        call,
        "node-1",
        "POST",
        "/audio/media/artwork",
        path_prefix="/audio/media/artwork",
        purpose="audio-proxy",
        timeout=5.0,
        body=body,
        headers={"Content-Type": "application/json"},
    )

    assert result == b'{"ok":true}'
    assert observed == {
        "method": "POST",
        "url": "http://127.0.0.1:32000/n/handle-2/audio/media/artwork",
        "data": body,
        "headers": {"Content-Type": "application/json"},
    }


async def test_terminal_snapshot_uses_scoped_gateway_handle():
    calls = []

    async def gateway_request(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return b"\xff\xd8jpeg-frame\xff\xd9"

    node = SimpleNamespace(id="node-1", host="192.0.2.1", api_port=7381, port=7382)
    state = SimpleNamespace(core_node_gateway_request=gateway_request)
    manager = TerminalBridgeManager(state)

    frame = await manager._make_frame_fn("node-1", node)()

    assert frame == b"\xff\xd8jpeg-frame\xff\xd9"
    assert calls == [(
        "node-1", "GET", "/display/snapshot",
        {"path_prefix": "/display/snapshot", "purpose": "terminal-snapshot", "timeout": 2.0},
    )]
