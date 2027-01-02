# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Controller → node bearer-token propagation tests.

The controller proxies snapshot, hints, metrics, power, codec, WebRTC and input
calls to a node's HTTP API. When that node runs with `--api-token`, the proxy
must send `Authorization: Bearer <token>`; without a configured token it must
keep the previous unauthenticated behavior. These tests use a real local HTTP
server as the fake node and assert the header, 401 handling, and that the token
never leaks into responses or logs.
"""

import json
import logging
import socket
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

from api import build_app
from auth import AuthConfig, AuthContext
from config import Config
import api as controller_api
from device_metrics import MetricSource, MetricsCollector
from scenarios import ScenarioManager
from state import AppState, NodeInfo
from stream import StreamManager, _RemoteStream

pytestmark = pytest.mark.unit

NODE_ID = "fake-token-node._ozma._udp.local."
TOKEN = "test-node-secret-token"
JPEG = b"\xff\xd8\xff\xe0fake-jpeg\xff\xd9"


class _FakeNodeHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def _handle(self, method: str) -> None:
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        record = {
            "method": method,
            "path": self.path,
            "headers": {k.lower(): v for k, v in self.headers.items()},
            "body": json.loads(raw) if raw else None,
        }
        self.server.requests.append(record)
        status, body, content_type = self.server.responder(method, record)
        if isinstance(body, (dict, list)):
            payload = json.dumps(body).encode()
        else:
            payload = body
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self) -> None:  # noqa: N802 — http.server API
        self._handle("GET")

    def do_POST(self) -> None:  # noqa: N802 — http.server API
        self._handle("POST")

    def do_DELETE(self) -> None:  # noqa: N802 — http.server API
        self._handle("DELETE")

    def log_message(self, *args) -> None:
        pass


def _default_responder(method: str, record: dict):
    path = record["path"]
    if path.startswith("/display/snapshot"):
        return 200, JPEG, "image/jpeg"
    if path.startswith("/webrtc/offer"):
        return 200, {"type": "answer", "sdp": "v=0"}, "application/json"
    if path.startswith("/agent/metrics"):
        return 200, {"cpu_usage": 1.0, "uptime": 2.0}, "application/json"
    return 200, {"ok": True}, "application/json"


@pytest.fixture
def fake_node():
    server = ThreadingHTTPServer(("127.0.0.1", 0), _FakeNodeHandler)
    server.requests = []
    server.responder = _default_responder
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield server
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


@pytest.fixture(autouse=True)
def _isolate_mesh_config(monkeypatch, tmp_path):
    """Keep build_app from writing controller/mesh_network.json in the repo."""
    import mesh_network

    monkeypatch.setattr(mesh_network, "CONFIG_PATH", tmp_path / "mesh_network.json")


def _node(port: int, *, api_token: str = "", host: str = "127.0.0.1") -> NodeInfo:
    return NodeInfo(
        id=NODE_ID,
        host=host,
        port=7331,
        role="compute",
        hw="x86_64",
        fw_version="0.1.0",
        proto_version=1,
        capabilities=["hid", "video", "audio", "power"],
        stream_port=port,
        stream_path="/stream/stream.m3u8",
        api_port=port,
        api_token=api_token,
    )


def _build_app(
    port: int,
    tmp_path: Path,
    *,
    global_token: str = "",
    node_token: str = "",
    auth_enabled: bool = False,
    mesh_ca=None,
    bt=None,
):
    state = AppState()
    state.node_api_token = global_token
    node = _node(port, api_token=node_token)
    state.nodes[NODE_ID] = node
    streams = StreamManager(state, static_dir=tmp_path / "streams")
    streams.register_node(node)
    scenarios = ScenarioManager(tmp_path / "scenarios.json", state)
    app = build_app(
        state,
        scenarios,
        streams=streams,
        auth_config=AuthConfig(enabled=auth_enabled),
        node_api_token=global_token,
        mesh_ca=mesh_ca,
        bt=bt,
    )
    return app, state


def _client(app):
    from fastapi.testclient import TestClient

    return TestClient(app)


def test_c5a_graph_projects_usb_instances_and_only_authorized_provider_evidence(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    import evdev
    from evdev import ecodes as codes
    from routing import device_projection

    usb_root, input_root = tmp_path / "usb", tmp_path / "inputs"
    usb_root.mkdir()
    input_root.mkdir()
    catalog_path = Path(__file__).resolve().parents[2] / "fixtures/core-plan/c5a-device-catalog.json"
    monkeypatch.setenv("OZMA_DEVICE_CATALOG", str(catalog_path))
    for path, vid, pid, device_class in (
        ("1-3", "1234", "0003", "09"),
        ("1-3.1", "3434", "0930", "00"),
        ("1-3.2", "3434", "0930", "00"),
        ("1-3.3", "1234", "0002", "00"),
        ("1-3.4", "3434", "0930", "00"),
    ):
        device = usb_root / path
        device.mkdir()
        for attr, value in (("idVendor", vid), ("idProduct", pid), ("bDeviceClass", device_class)):
            (device / attr).write_text(value)
    for index in range(1, 5):
        event = input_root / f"event{index}"
        event.mkdir()
        interface = usb_root / f"1-3.{index}/1-3.{index}:1.0/input0"
        interface.mkdir(parents=True)
        (event / "device").symlink_to(interface)

    class FixtureEvdev:
        def __init__(self, path):
            self.path = path
            if path.endswith("event4"):
                raise PermissionError(path)

        def capabilities(self):
            if self.path.endswith("event3"):
                return {codes.EV_KEY: [codes.BTN_LEFT], codes.EV_REL: [codes.REL_X]}
            return {codes.EV_KEY: [codes.KEY_A]}

        def close(self):
            pass

    monkeypatch.setattr(evdev, "InputDevice", FixtureEvdev)
    real_project = device_projection.project_local_usb
    monkeypatch.setattr(device_projection, "project_local_usb", lambda graph, catalog: real_project(
        graph, catalog, usb_root=usb_root, input_root=input_root,
    ))
    payload = {"sensors": [{
        "id": "sht31-44", "type": "sht31", "timestamp": time.time(), "sample_current": True,
        "values": {"temperature": 25.0, "relative_humidity": 50.0},
        "provider": {
            "id": "device_ir", "artifact_id": "sht31", "artifact_version": 2,
            "spec_digest": "a" * 64, "provenance": {"source": "fixture"},
            "bindings": [{"id": "i2c", "kind": "i2c", "bus": 1, "address": 68, "ten_bit": False}],
        },
    }]}
    fake_node.responder = lambda method, record: (200, payload, "application/json")
    app, state = _build_app(fake_node.server_port, tmp_path, node_token=TOKEN)
    client = _client(app)
    route = f"/api/v1/graph?include_peripherals=true&sensor_node={NODE_ID}"
    response = client.get(route)
    assert response.status_code == 200
    graph = response.json()
    devices = {device["id"]: device for device in graph["devices"]}
    dock = devices["usb:1-3"]
    assert dock["type"] == "usb_hub"
    assert dock["properties"]["catalog_models"][0]["id"] == "fixture-dock"
    assert dock["properties"]["internal_topology"] == "unknown"
    assert not dock["properties"]["capabilities"]
    for port_number in range(1, 5):
        port_id = f"usb-port:{port_number}"
        port = next(port for port in dock["ports"] if port["id"] == port_id)
        assert port["properties"]["directional_port"]["connector"] == {
            "resource": {"scope": "controller", "resource_id": dock["id"]}, "connector_id": port_id,
        }
        assert port["state"]["connected_to"] == [{"device_id": f"usb:1-3.{port_number}", "port_id": "usb-upstream"}]
    for index in (1, 2):
        keyboard = devices[f"usb:1-3.{index}"]["properties"]
        assert keyboard["model_observation"]["candidates"] == ["fixture-keyboard"]
        capability, = keyboard["capabilities"]
        assert capability["observation"]["capability"] == "input.keyboard.read"
        assert capability["observation"]["target"] == {"scope": "controller", "resource_id": f"usb:1-3.{index}"}
        assert capability["binding"]["path"].endswith(f"event{index}")
        assert any(item["requirement"] == "catalog_functionality" for item in keyboard["residuals"])
    mouse = devices["usb:1-3.3"]["properties"]
    assert mouse["model_observation"]["candidates"] == ["fixture-mouse-revision-a", "fixture-mouse-revision-b"]
    assert [item["observation"]["capability"] for item in mouse["capabilities"]] == ["input.mouse.read"]
    assert any(item["requirement"] == "model_identity" for item in mouse["residuals"])
    denied = devices["usb:1-3.4"]["properties"]
    assert not denied["capabilities"]
    assert any("Permission denied" in item["reason"] for item in denied["residuals"])
    sensor = next(device for device in devices.values() if device["type"] == "sensor")
    assert sensor["properties"]["provider"]["provenance"] == {"source": "fixture"}
    assert {c["observation"]["capability"] for c in sensor["properties"]["capabilities"]} == {
        "sensor.read.temperature", "sensor.read.relative_humidity",
    }
    assert sensor["properties"]["capabilities"][0]["binding"]["buses"] == payload["sensors"][0]["provider"]["bindings"]
    assert fake_node.requests[-1]["path"] == "/sensors"
    assert fake_node.requests[-1]["headers"]["authorization"] == f"Bearer {TOKEN}"
    assert "device_residuals" not in client.get("/api/v1/graph").json()
    assert not list(state.routing_graph.devices())

    for status, reason in ((503, "unavailable"), (501, "unsupported"), (401, "denied")):
        fake_node.responder = lambda method, record: (status, {}, "application/json")
        graph = client.get(f"/api/v1/graph?sensor_node={NODE_ID}").json()
        assert not graph["devices"]
        assert reason in graph["device_residuals"][0]["reason"]

    fake_node.responder = lambda method, record: (200, payload, "application/json")
    for timestamp, current in ((None, True), (time.time() - 60, True), (time.time() + 60, True), (time.time(), False)):
        payload["sensors"][0].update(timestamp=timestamp, sample_current=current)
        graph = client.get(f"/api/v1/graph?sensor_node={NODE_ID}").json()
        properties = graph["devices"][0]["properties"]
        assert properties["capabilities"] == []
        assert "No fresh successful sample" in properties["residuals"][0]["reason"]

    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    monkeypatch.setattr(controller_api, "verify_jwt", lambda token, key: {"sub": "reader", "scopes": ["read"]})
    app, state = _build_app(fake_node.server_port, tmp_path, auth_enabled=True, mesh_ca=mesh_ca)
    state.nodes[NODE_ID].owner_id = "other-user"
    request_count = len(fake_node.requests)
    denied_response = _client(app).get(
        f"/api/v1/graph?sensor_node={NODE_ID}", headers={"Authorization": "Bearer read-token"},
    )
    assert denied_response.status_code == 200
    assert not denied_response.json()["devices"]
    assert "denied" in denied_response.json()["device_residuals"][0]["reason"]
    assert len(fake_node.requests) == request_count


@pytest.mark.parametrize('multiple', [False, True])
def test_received_pair_requires_admin_even_on_trusted_mesh(tmp_path, monkeypatch, multiple):
    from types import SimpleNamespace
    import pair_delivery

    monkeypatch.delenv('OZMA_FEDERATION_PAIR_FILE', raising=False)
    if multiple:
        tmp_path.chmod(0o700)
        monkeypatch.setenv('OZMA_PAIR_INBOX_CONFIG', str(tmp_path/'inboxes'))
        service = SimpleNamespace(lock=threading.Lock(), slot=tmp_path/'alice.offer',
                                  handoff=tmp_path/'alice.handoff')
        monkeypatch.setattr(pair_delivery, 'configured_inboxes', lambda: {'alice': service})
        monkeypatch.setattr(pair_delivery, '_install_listeners', lambda *_: None)
    monkeypatch.setattr(controller_api, 'is_wireguard_source', lambda *_: True)
    monkeypatch.setattr(controller_api, 'verify_jwt', lambda token, _: {
        'sub': 'fixture', 'scopes': ['read', 'write', 'admin'] if token == 'admin' else ['read']
    })
    ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b'test-public-key'))
    app, _ = _build_app(1, tmp_path, auth_enabled=True, mesh_ca=ca)
    endpoint = '/api/v1/federation/pair'
    with _client(app) as client:
        assert client.get(endpoint).status_code in (401, 403)
        assert client.get(endpoint, headers={'Authorization': 'Bearer reader'}).status_code == 403
        response = client.get(endpoint, headers={'Authorization': 'Bearer admin'})
        assert response.status_code == 200
        if multiple:
            assert response.json() == {'available': False, 'inboxes': [{'sender': 'alice'}]}
            inbox = endpoint + '/inbox/alice'
            for suffix in ('', '/request', '/start', '/launch', '/stop'):
                request = client.post if suffix else client.get
                assert request(inbox + suffix).status_code in (401, 403)
                assert request(inbox + suffix, headers={'Authorization': 'Bearer reader'}).status_code == 403
            assert client.get(inbox, headers={'Authorization': 'Bearer admin'}).json() == {'available': False}
        else:
            assert response.json() == {'available': False}


def test_agent_control_and_schema_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(1, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca)
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    assert client.get("/api/v1/agent/tool-schema", headers=read_headers).status_code != 403
    assert client.get("/api/v1/vision/providers", headers=read_headers).status_code != 403
    assert client.get("/api/v1/agent/tool-schema", headers=write_headers).status_code == 403
    assert client.post("/api/v1/agent/control", json={"action": "screenshot"}, headers=write_headers).status_code != 403
    assert client.post("/api/v1/agent/control", json={"action": "screenshot"}, headers=read_headers).status_code == 403


def test_current_user_requires_read_scope(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(1, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca)
    client = _client(app)
    assert client.get("/api/v1/users/me", headers={"Authorization": "Bearer read-token"}).status_code == 200
    assert client.get("/api/v1/users/me", headers={"Authorization": "Bearer write-token"}).status_code == 403


def test_visual_test_and_testbench_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(1, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca)
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    for path in (
        "/api/v1/tests/test-1",
        "/api/v1/tests/history",
        "/api/v1/testbench/harnesses",
        "/api/v1/testbench/runs",
        "/api/v1/testbench/suites",
    ):
        assert client.get(path, headers=read_headers).status_code != 403
        assert client.get(path, headers=write_headers).status_code == 403
    for method, path, kwargs in (
        ("post", "/api/v1/tests/run", {"json": {"test": {}}}),
        ("post", "/api/v1/tests/abort/test-1", {}),
        ("post", "/api/v1/testbench/harnesses/load", {"json": {"directory": "/tmp"}}),
        ("post", "/api/v1/testbench/run", {"json": {"harness_id": "demo", "node_id": "n1"}}),
        ("post", "/api/v1/testbench/run/parallel", {"json": {"harness_id": "demo", "node_ids": []}}),
        ("post", "/api/v1/testbench/suites/run", {"json": {"suite_id": "demo"}}),
    ):
        response = getattr(client, method)(path, headers=write_headers, **kwargs)
        assert response.status_code != 403


def test_broadcast_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(1, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca)
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    for path in ("/api/v1/broadcast/status", "/api/v1/broadcast/scenes", "/api/v1/broadcast/sources"):
        assert client.get(path, headers=read_headers).status_code != 403
        assert client.get(path, headers=write_headers).status_code == 403
    for method, path, kwargs in (
        ("post", "/api/v1/broadcast/scenes", {"json": {"id": "s", "name": "Scene"}}),
        ("post", "/api/v1/broadcast/transition", {}),
        ("post", "/api/v1/broadcast/audio/mute", {"json": {"source_id": "x", "muted": True}}),
    ):
        response = getattr(client, method)(path, headers=write_headers, **kwargs)
        assert response.status_code != 403
        response = getattr(client, method)(path, headers=read_headers, **kwargs)
        assert response.status_code == 403
        assert getattr(client, method)(path, headers=read_headers, **kwargs).status_code == 403


def test_notification_replay_itsm_and_schedule_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(1, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca)
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    for path in (
        "/api/v1/notifications/config",
        "/api/v1/notifications",
        "/api/v1/replay/status",
        "/api/v1/itsm/status",
        "/api/v1/schedule",
    ):
        assert client.get(path, headers=read_headers).status_code != 403
        assert client.get(path, headers=write_headers).status_code == 403
    for method, path, kwargs in (
        ("post", "/api/v1/notifications/test", {"json": {}}),
        ("post", "/api/v1/notifications/demo/read", {}),
        ("post", "/api/v1/replay/save", {"json": {"source_id": "demo"}}),
        ("delete", "/api/v1/schedule/0", {}),
    ):
        read_response = getattr(client, method)(path, headers=read_headers, **kwargs)
        write_response = getattr(client, method)(path, headers=write_headers, **kwargs)
        assert read_response.status_code == 403, read_response.text
        assert write_response.status_code != 403, write_response.text


def test_codec_inventory_and_resolution_require_read_scope(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        1, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    for method, path, kwargs in (
        ("get", "/api/v1/codecs", {}),
        ("post", "/api/v1/codecs/resolve", {"json": {}}),
    ):
        allowed = getattr(client, method)(path, headers=read_headers, **kwargs)
        denied = getattr(client, method)(path, headers=write_headers, **kwargs)
        assert allowed.status_code != 403, (path, allowed.text)
        assert denied.status_code == 403, (path, denied.text)


def test_connect_status_checks_and_auth_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(1, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca)
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    # Connect status is intentionally an auth-exempt health document.
    for headers in (read_headers, write_headers):
        assert client.get("/api/v1/connect/status", headers=headers).status_code == 200
    path = "/api/v1/connect/check/basic"
    assert client.get(path, headers=read_headers).status_code != 403
    assert client.get(path, headers=write_headers).status_code == 403
    for path, kwargs in (
        ("/api/v1/connect/login", {"json": {}}),
        ("/api/v1/connect/logout", {}),
    ):
        assert client.post(path, headers=read_headers, **kwargs).status_code == 403
        assert client.post(path, headers=write_headers, **kwargs).status_code != 403


def test_camera_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        1, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    for path in ("/api/v1/cameras", "/api/v1/cameras/access-log"):
        allowed = client.get(path, headers=read_headers)
        denied = client.get(path, headers=write_headers)
        assert allowed.status_code != 403, (path, allowed.text)
        assert denied.status_code == 403, (path, denied.text)
    read_denied = client.post("/api/v1/cameras", json={}, headers=read_headers)
    write_allowed = client.post("/api/v1/cameras", json={}, headers=write_headers)
    assert read_denied.status_code == 403, read_denied.text
    assert write_allowed.status_code != 403, write_allowed.text
    for path in (
        "/api/v1/cameras/demo/snapshot",
        "/api/v1/cameras/demo/advise",
    ):
        allowed = client.get(path, headers=read_headers) if path.endswith("snapshot") else client.post(path, json={}, headers=read_headers)
        denied = client.get(path, headers=write_headers) if path.endswith("snapshot") else client.post(path, json={}, headers=write_headers)
        assert allowed.status_code != 403, (path, allowed.text)
        assert denied.status_code == 403, (path, denied.text)
    write_denied = client.post(
        "/api/v1/cameras/demo/start", headers=read_headers
    )
    write_allowed = client.post(
        "/api/v1/cameras/demo/start", headers=write_headers
    )
    assert write_denied.status_code == 403, write_denied.text
    assert write_allowed.status_code != 403, write_allowed.text
    for path in ("/api/v1/cameras/whip", "/api/v1/cameras/whip/demo"):
        allowed = client.get(path, headers=read_headers)
        denied = client.get(path, headers=write_headers)
        assert allowed.status_code != 403, (path, allowed.text)
        assert denied.status_code == 403, (path, denied.text)
    offer_denied = client.post(
        "/api/v1/cameras/whip",
        content="v=0",
        headers={**read_headers, "content-type": "application/sdp"},
    )
    offer_allowed = client.post(
        "/api/v1/cameras/whip",
        content="v=0",
        headers={**write_headers, "content-type": "application/sdp"},
    )
    assert offer_denied.status_code == 403, offer_denied.text
    assert offer_allowed.status_code != 403, offer_allowed.text
    for method, path in (
        ("patch", "/api/v1/cameras/whip/demo"),
        ("delete", "/api/v1/cameras/whip/demo"),
    ):
        denied = getattr(client, method)(path, headers=read_headers)
        allowed = getattr(client, method)(path, headers=write_headers)
        assert denied.status_code == 403, (path, denied.text)
        assert allowed.status_code != 403, (path, allowed.text)


def test_recording_and_network_health_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        1,
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_routes = [
        ("GET", "/api/v1/session-recording/status"),
        ("GET", "/api/v1/session-recording/list"),
        ("GET", "/api/v1/network/health"),
        ("GET", f"/api/v1/network/health/{NODE_ID}"),
    ]
    write_routes = [
        ("POST", "/api/v1/session-recording/start"),
        ("POST", "/api/v1/session-recording/stop"),
    ]
    for method, path in read_routes:
        allowed = getattr(client, method.lower())(
            path, headers={"Authorization": "Bearer read-token"}
        )
        denied = getattr(client, method.lower())(
            path, headers={"Authorization": "Bearer write-token"}
        )
        assert allowed.status_code != 403, (path, allowed.text)
        assert denied.status_code == 403, (path, denied.text)
    for method, path in write_routes:
        allowed = client.post(
            path, json={}, headers={"Authorization": "Bearer write-token"}
        )
        denied = client.post(
            path, json={}, headers={"Authorization": "Bearer read-token"}
        )
        assert allowed.status_code != 403, (path, allowed.text)
        assert denied.status_code == 403, (path, denied.text)


def test_routing_graph_reads_require_read_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    routes = [
        "/api/v1/graph",
        "/api/v1/graph/devices",
        "/api/v1/graph/devices/missing",
        "/api/v1/graph/links",
    ]
    for path in routes:
        allowed = client.get(path, headers={"Authorization": "Bearer read-token"})
        assert allowed.status_code != 403, (path, allowed.text)
        denied = client.get(path, headers={"Authorization": "Bearer write-token"})
        assert denied.status_code == 403, (path, denied.text)


def test_terminal_http_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        1,
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    listed = client.get("/api/v1/terminal/sessions", headers=read_headers)
    assert listed.status_code == 200, listed.text
    assert client.get("/api/v1/terminal/sessions", headers=write_headers).status_code == 403
    for path, body in (
        ("/api/v1/terminal/create", {"node_id": "missing"}),
        ("/api/v1/terminal/missing/close", None),
        ("/api/v1/terminal/missing/resize", {"rows": 24, "cols": 80}),
    ):
        denied = client.post(path, json=body, headers=read_headers) if body is not None else client.post(path, headers=read_headers)
        assert denied.status_code == 403, (path, denied.text)
        allowed = client.post(path, json=body, headers=write_headers) if body is not None else client.post(path, headers=write_headers)
        assert allowed.status_code != 403, (path, allowed.text)


def test_screen_paste_and_keyboard_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        1,
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_routes = [
        ("/api/v1/screen/read", {"node_id": "missing"}),
        ("/api/v1/screen/read-prompt", {"node_id": "missing"}),
        ("/api/v1/screen/find-button", {"node_id": "missing", "label": "OK"}),
        ("/api/v1/screen/vectors", {"node_id": "missing"}),
        ("/api/v1/paste/layouts", None),
        ("/api/v1/keyboards", None),
        ("/api/v1/keyboards/abcd/via/version", None),
        ("/api/v1/keyboards/abcd/via/layers", None),
    ]
    for path, body in read_routes:
        response = client.post(path, json=body, headers={"Authorization": "Bearer read-token"}) if body is not None else client.get(path, headers={"Authorization": "Bearer read-token"})
        assert response.status_code != 403, (path, response.text)
        denied = client.post(path, json=body, headers={"Authorization": "Bearer write-token"}) if body is not None else client.get(path, headers={"Authorization": "Bearer write-token"})
        assert denied.status_code == 403, (path, denied.text)

    for token, expected in (("read-token", 403), ("write-token", 503)):
        response = client.post(
            "/api/v1/paste/key",
            json={"key": "enter"},
            headers={"Authorization": f"Bearer {token}"},
        )
        assert response.status_code == expected, response.text


def test_local_rgb_and_motion_routes_require_scopes(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-only-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_routes = [
        ("/api/v1/rgb/zones", "get"),
        ("/api/v1/rgb/compositor", "get"),
        ("/api/v1/motion/devices", "get"),
    ]
    write_routes = [
        ("/api/v1/rgb/ambient", "post"),
        ("/api/v1/rgb/note", "post"),
        ("/api/v1/motion/camera/move", "post"),
        ("/api/v1/motion/camera/stop", "post"),
        ("/api/v1/motion/camera/preset", "post"),
    ]
    for path, method in read_routes:
        denied = getattr(client, method)(path, headers={"Authorization": "Bearer write-only-token"})
        allowed = getattr(client, method)(path, headers={"Authorization": "Bearer read-token"})
        assert denied.status_code == 403, (path, denied.text)
        assert allowed.status_code != 403, (path, allowed.text)
    for path, method in write_routes:
        denied = getattr(client, method)(path, json={}, headers={"Authorization": "Bearer read-token"})
        allowed = getattr(client, method)(path, json={}, headers={"Authorization": "Bearer write-only-token"})
        assert denied.status_code == 403, (path, denied.text)
        assert allowed.status_code != 403, (path, allowed.text)


def test_node_connect_read_proxies_require_read_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    fake_node.responder = lambda _method, record: (
        200,
        {"ok": True, "surface": record["path"]},
        "application/json",
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    urls = [
        f"/api/v1/nodes/{NODE_ID}/connect/status",
        f"/api/v1/nodes/{NODE_ID}/connect/peers",
        f"/api/v1/nodes/{NODE_ID}/connect/events",
    ]
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    for url in urls:
        denied = client.get(url, headers=write_headers)
        allowed = client.get(url, headers=read_headers)
        assert denied.status_code == 403, denied.text
        assert allowed.status_code == 200, allowed.text
    assert [record["path"] for record in fake_node.requests] == [
        "/api/v1/connect/status",
        "/api/v1/connect/peers",
        "/api/v1/connect/events",
    ]


@pytest.mark.parametrize(
    "url,body",
    [
        (f"/api/v1/nodes/{NODE_ID}/proxy/input/key", {"key": "a"}),
        (f"/api/v1/nodes/{NODE_ID}/proxy/input/mouse", {"x": 1, "y": 2}),
        (f"/api/v1/nodes/{NODE_ID}/proxy/input/type", {"text": "hello"}),
        (f"/api/v1/nodes/{NODE_ID}/proxy/webrtc/bitrate", {"bitrate": 1000}),
        (f"/api/v1/input/{NODE_ID}/key", {"key": "a"}),
        (f"/api/v1/input/{NODE_ID}/pointer", {"x": 1, "y": 2}),
    ],
)
def test_kvm_input_routes_require_write_scope(
    fake_node, tmp_path, monkeypatch, url, body
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    denied = client.post(
        url, json=body, headers={"Authorization": "Bearer read-token"}
    )
    assert denied.status_code == 403, denied.text
    allowed = client.post(
        url, json=body, headers={"Authorization": "Bearer write-token"}
    )
    assert allowed.status_code != 403, allowed.text


@pytest.mark.parametrize(
    "method,path,body,scope",
    [
        ("get", "/api/v1/macros", None, "read"),
        ("post", "/api/v1/macros/record/start", {}, "write"),
        ("post", "/api/v1/macros/record/stop", None, "write"),
        ("post", "/api/v1/macros/example/play", None, "write"),
        ("delete", "/api/v1/macros/example", None, "write"),
        ("post", "/api/v1/macros/script", {"script": ""}, "write"),
    ],
)
def test_macro_routes_require_matching_scope(
    fake_node, tmp_path, monkeypatch, method, path, body, scope
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    request = getattr(client, method)
    kwargs = {"headers": {"Authorization": "Bearer read-token"}}
    if body is not None:
        kwargs["json"] = body
    wrong_scope = "read" if scope == "write" else "write"
    kwargs["headers"] = {"Authorization": f"Bearer {wrong_scope}-token"}
    denied = request(path, **kwargs)
    assert denied.status_code == 403, denied.text
    allowed_headers = {"Authorization": f"Bearer {scope}-token"}
    kwargs["headers"] = allowed_headers
    allowed = request(path, **kwargs)
    assert allowed.status_code != 403, allowed.text


# (method, controller URL, request JSON, expected node path prefix)
PROXY_CASES = [
    ("post", f"/api/v1/nodes/{NODE_ID}/proxy/input/key", {"key": "a"}, "/input/key"),
    (
        "post",
        "/api/v1/audio/room-correction/apply",
        {"node_id": NODE_ID, "profile_id": "p1"},
        "/audio/room-correction/apply",
    ),
    (
        "post",
        f"/api/v1/streams/{NODE_ID}/webrtc",
        {"type": "offer", "sdp": "v=0"},
        "/webrtc/offer",
    ),
    ("get", f"/api/v1/streams/{NODE_ID}/snapshot", None, "/display/snapshot"),
    ("get", f"/api/v1/nodes/{NODE_ID}/ui/hints", None, "/ui/hints"),
    ("get", f"/api/v1/nodes/{NODE_ID}/ui/windows", None, "/ui/windows"),
    ("get", f"/api/v1/nodes/{NODE_ID}/power/state", None, "/power/state"),
    ("get", f"/api/v1/nodes/{NODE_ID}/pd/state", None, "/pd/state"),
    ("post", f"/api/v1/nodes/{NODE_ID}/power/pause", {}, "/power/pause"),
    ("post", f"/api/v1/nodes/{NODE_ID}/power/resume", {}, "/power/resume"),
    ("get", f"/api/v1/nodes/{NODE_ID}/display", None, "/api/v1/connection"),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/display/select",
        {"index": 1},
        "/display/select",
    ),
    ("get", f"/api/v1/nodes/{NODE_ID}/usb", None, "/usb"),
    ("get", f"/api/v1/nodes/{NODE_ID}/usb/media", None, "/usb/media"),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/usb/media/start",
        {"path": "/srv/images/disk.raw"},
        "/usb/media/start",
    ),
    ("get", f"/api/v1/nodes/{NODE_ID}/usb/nbd", None, "/usb/nbd"),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/usb/hotplug?since=12&limit=4",
        None,
        "/usb/hotplug?since=12&limit=4",
    ),
    ("get", f"/api/v1/streams/{NODE_ID}/codec", None, "/codec"),
    ("get", f"/api/v1/remote/{NODE_ID}/screenshot", None, "/display/snapshot"),
    ("get", f"/api/v1/nodes/{NODE_ID}/hardware", None, "/hardware"),
    ("get", f"/api/v1/nodes/{NODE_ID}/hardware/summary", None, "/hardware/summary"),
    ("get", f"/api/v1/nodes/{NODE_ID}/hardware/sensors", None, "/hardware/sensors"),
    ("get", f"/api/v1/nodes/{NODE_ID}/thermal/status", None, "/api/v1/thermal/status"),
    ("get", f"/api/v1/nodes/{NODE_ID}/thermal/zones", None, "/api/v1/thermal/zones"),
    ("get", f"/api/v1/nodes/{NODE_ID}/thermal/fans", None, "/api/v1/thermal/fans"),
    ("get", f"/api/v1/nodes/{NODE_ID}/thermal/profiles", None, "/api/v1/thermal/profiles"),
    ("get", f"/api/v1/nodes/{NODE_ID}/storage", None, "/storage"),
    ("get", f"/api/v1/nodes/{NODE_ID}/storage/health", None, "/storage/health"),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/storage/smart?device=/dev/nvme0n1",
        None,
        "/storage/smart",
    ),
    ("get", f"/api/v1/nodes/{NODE_ID}/apps", None, "/apps"),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/apps/4242/terminate",
        {"start_time": 12345},
        "/apps/4242/terminate",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/apps/4242/signal",
        {"signal": "TERM", "start_time": 12345},
        "/apps/4242/signal",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/apps/4242/suspend",
        {"start_time": 12345},
        "/apps/4242/suspend",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/apps/4242/resume",
        {"start_time": 12345},
        "/apps/4242/resume",
    ),
    ("get", f"/api/v1/nodes/{NODE_ID}/self", None, "/self"),
    ("get", f"/api/v1/nodes/{NODE_ID}/bluetooth/status", None, "/bluetooth/status"),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/bluetooth/devices?limit=5",
        None,
        "/bluetooth/devices",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/bluetooth/scan",
        {"duration_seconds": 3},
        "/bluetooth/scan",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/bluetooth/pair",
        {"address": "AA:BB:CC:DD:EE:FF"},
        "/bluetooth/pair",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/bluetooth/connect",
        {"address": "AA:BB:CC:DD:EE:FF"},
        "/bluetooth/connect",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/bluetooth/disconnect",
        {"address": "AA:BB:CC:DD:EE:FF"},
        "/bluetooth/disconnect",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/bluetooth/forget",
        {"address": "AA:BB:CC:DD:EE:FF"},
        "/bluetooth/forget",
    ),
    ("get", f"/api/v1/nodes/{NODE_ID}/serial/status", None, "/serial/status"),
    ("get", f"/api/v1/nodes/{NODE_ID}/serial/state", None, "/serial/state"),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/serial/buffer?lines=12&ignored=x",
        None,
        "/serial/buffer",
    ),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/serial/text?lines=12&ignored=x",
        None,
        "/serial/text",
    ),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/serial/read?max=64&since=0",
        None,
        "/serial/read",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/serial/write",
        {"hex": "0a0d"},
        "/serial/write",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/serial/send",
        {"text": "boot\n"},
        "/serial/send",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/rpa/click_element",
        {"id": "submit-btn"},
        "/api/v1/rpa/click_element",
    ),
    ("get", f"/api/v1/audio/nodes?node_id={NODE_ID}", None, "/audio/nodes"),
    (
        "post",
        "/api/v1/audio/room-correction/sweep",
        {"node_id": NODE_ID, "source": "ozma-vm1.monitor", "sink": "ozma-vm1"},
        "/audio/sweep",
    ),
]


@pytest.mark.parametrize("method,url,body,node_path", PROXY_CASES)
def test_proxy_sends_configured_bearer_token(
    fake_node, tmp_path, method, url, body, node_path
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)

    response = client.get(url) if method == "get" else client.post(url, json=body)

    assert response.status_code == 200, response.text
    assert fake_node.requests, f"{url} did not reach the node"
    record = fake_node.requests[-1]
    assert record["path"].startswith(node_path)
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_capture_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        1,
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_routes = [
        ("/api/v1/captures", "get", None),
        ("/api/v1/captures/source0", "get", None),
        ("/api/v1/captures/source0/mjpeg", "get", None),
        ("/api/v1/captures/source0/ocr", "post", {}),
        ("/api/v1/captures/source0/text", "get", None),
        ("/api/v1/captures/resolutions", "get", None),
    ]
    write_routes = [("/api/v1/captures/source0/edid", "post", {})]

    def call(url, method, body, token):
        headers = {"Authorization": f"Bearer {token}"}
        return client.get(url, headers=headers) if method == "get" else client.post(
            url, json=body, headers=headers
        )

    for route in read_routes:
        assert call(*route, "read-token").status_code != 403
        assert call(*route, "write-token").status_code == 403
    for route in write_routes:
        assert call(*route, "read-token").status_code == 403
        assert call(*route, "write-token").status_code != 403


def test_usb_hotplug_proxy_forwards_validated_query(fake_node, tmp_path):
    expected = {
        "ok": True,
        "events": [{"sequence": 9, "kind": "attach", "state": "attached"}],
        "capacity": 64,
        "next_sequence": 10,
    }
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(
        f"/api/v1/nodes/{NODE_ID}/usb/hotplug?since=8&limit=1"
    )

    assert response.status_code == 200, response.text
    assert response.json() == expected
    record = fake_node.requests[-1]
    assert record["path"] == "/usb/hotplug?since=8&limit=1"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


@pytest.mark.parametrize(
    "query",
    [
        "since=-1",
        "since=18446744073709551616",
        "limit=-1",
        "limit=65",
        "since=1&since=2",
        "unknown=1",
    ],
)
def test_usb_hotplug_proxy_rejects_invalid_query(fake_node, tmp_path, query):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(
        f"/api/v1/nodes/{NODE_ID}/usb/hotplug?{query}"
    )

    assert response.status_code == 400, response.text
    assert fake_node.requests == []


def test_usb_observability_proxies_require_read_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    base = f"/api/v1/nodes/{NODE_ID}/usb/media"
    denied = client.get(base, headers={"Authorization": "Bearer write-token"})
    allowed = client.get(base, headers={"Authorization": "Bearer read-token"})

    assert denied.status_code == 403, denied.text
    assert allowed.status_code == 200, allowed.text
    assert len(fake_node.requests) == 1
    assert fake_node.requests[0]["path"] == "/usb/media"


def test_usb_gadget_status_requires_read_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    url = f"/api/v1/nodes/{NODE_ID}/usb"
    denied = client.get(url, headers={"Authorization": "Bearer write-token"})
    allowed = client.get(url, headers={"Authorization": "Bearer read-token"})
    assert denied.status_code == 403, denied.text
    assert allowed.status_code == 200, allowed.text
    assert fake_node.requests[-1]["path"] == "/usb"


def test_usb_gadget_status_uses_core_gateway_without_forwarding_node_token(
    fake_node, tmp_path
):
    from types import SimpleNamespace

    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(
            status_code=200,
            content=b'{"devices":[],"count":0}',
        )

    app, state = _build_app(
        fake_node.server_address[1], tmp_path,
        global_token=TOKEN, node_token="node-secret",
    )
    state.core_node_http = node_http

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/usb")

    assert response.status_code == 200
    assert response.json() == {"devices": [], "count": 0}
    assert calls == [(NODE_ID, "GET", "/usb", {"timeout": 5.0})]
    assert "node-secret" not in response.text


def test_capability_node_gateway_requires_node_use_permission(
    fake_node, tmp_path, monkeypatch
):
    from types import SimpleNamespace

    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path))
        return SimpleNamespace(status_code=200, content=b'{"devices":[]}')

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else None
        ),
    )
    app, state = _build_app(
        fake_node.server_address[1], tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    state.nodes[NODE_ID].owner_id = "node-owner"
    state.core_node_http = node_http
    client = _client(app)
    headers = {"Authorization": "Bearer read-token"}

    denied = client.get(f"/api/v1/nodes/{NODE_ID}/usb", headers=headers)
    assert denied.status_code == 403, denied.text
    assert denied.json()["detail"] == "Use permission required for this node"
    assert calls == []

    state.nodes[NODE_ID].share_permissions["reader"] = "use"
    allowed = client.get(f"/api/v1/nodes/{NODE_ID}/usb", headers=headers)
    assert allowed.status_code == 200, allowed.text
    assert calls == [(NODE_ID, "GET", "/usb")]


@pytest.mark.parametrize(
    "method,url,body,node_path,gateway",
    [
        ("get", f"/api/v1/audio/nodes?node_id={NODE_ID}", None, "/audio/nodes", False),
        ("get", f"/api/v1/audio/graph?node_id={NODE_ID}", None, "/audio/graph", False),
        ("post", "/api/v1/audio/media/artwork", {"node_id": NODE_ID, "artwork": "x" * (40 * 1024)}, "/audio/media/artwork", True),
        ("post", "/api/v1/audio/room-correction/sweep", {"node_id": NODE_ID, "source": "mic", "sink": "speakers"}, "/audio/sweep", False),
        ("get", f"/api/v1/audio/room-correction/profile?node_id={NODE_ID}", None, "/audio/room-correction/profile", False),
        ("post", "/api/v1/audio/room-correction/play", {"node_id": NODE_ID, "track": "demo", "sink": "speakers"}, "/audio/play", False),
    ],
)
def test_capability_audio_node_selection_requires_use_before_gateway(
    fake_node, tmp_path, monkeypatch, method, url, body, node_path, gateway
):
    from types import SimpleNamespace

    calls = []

    async def node_http(node_id, verb, path, **kwargs):
        calls.append((node_id, verb, path, kwargs))
        return SimpleNamespace(status_code=200, content=b'{"ok":true}', text='{"ok":true}')

    async def gateway_request(node_id, verb, path, **kwargs):
        calls.append((node_id, verb, path, kwargs))
        return b'{"ok":true}'

    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    monkeypatch.setattr(controller_api, "verify_jwt", lambda _token, _key: {"sub": "reader", "scopes": ["read", "write"]})
    app, state = _build_app(
        fake_node.server_port, tmp_path, global_token=TOKEN,
        auth_enabled=True, mesh_ca=mesh_ca,
    )
    node = state.nodes[NODE_ID]
    node.owner_id = "other-user"
    state.core_node_http = node_http
    state.core_node_gateway_request = gateway_request
    client = _client(app)
    headers = {"Authorization": "Bearer reader-token"}

    def send():
        return (client.post(url, json=body, headers=headers) if method == "post"
                else client.get(url, headers=headers))

    denied = send()
    assert denied.status_code == 403, denied.text
    assert denied.json()["detail"] == "Use permission required for this node"
    assert calls == []
    assert fake_node.requests == []

    node.share_permissions["reader"] = "use"
    allowed = send()
    assert allowed.status_code == 200, allowed.text
    assert allowed.json() == {"ok": True}
    assert len(calls) == 1
    assert calls[0][:3] == (NODE_ID, "POST" if method == "post" else "GET", node_path)
    if gateway:
        assert calls[0][3]["path_prefix"] == node_path
        assert "headers" in calls[0][3]
    else:
        assert "authorization" not in str(calls[0][3]).lower()
    assert TOKEN not in str(calls)
    assert fake_node.requests == []


def test_capability_bluetooth_pair_key_push_requires_node_use(
    fake_node, tmp_path, monkeypatch
):
    from types import SimpleNamespace

    calls = []

    async def node_http(*args, **kwargs):
        calls.append((args, kwargs))
        return SimpleNamespace(status_code=204, content=b"")

    key = SimpleNamespace(
        adapter_mac="AA:BB:CC:DD:EE:01", device_mac="AA:BB:CC:DD:EE:02",
        device_name="headset", info_contents="opaque-pairing-data",
    )
    bt = SimpleNamespace(available=True, export_pair_key=lambda _address: key)
    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    monkeypatch.setattr(controller_api, "verify_jwt", lambda _token, _key: {"sub": "reader", "scopes": ["write"]})
    app, state = _build_app(
        fake_node.server_port, tmp_path, global_token=TOKEN,
        auth_enabled=True, mesh_ca=mesh_ca, bt=bt,
    )
    node = state.nodes[NODE_ID]
    node.owner_id = "other-user"
    state.core_node_http = node_http
    client = _client(app)
    url = "/api/v1/bluetooth/pair-keys/push-to-node"
    body = {"address": key.device_mac, "node_id": NODE_ID}
    headers = {"Authorization": "Bearer reader-token"}

    denied = client.post(url, json=body, headers=headers)
    assert denied.status_code == 403, denied.text
    assert calls == []
    assert fake_node.requests == []

    node.share_permissions["reader"] = "use"
    allowed = client.post(url, json=body, headers=headers)
    assert allowed.status_code == 200, allowed.text
    assert len(calls) == 1
    assert calls[0][0][:3] == (NODE_ID, "POST", "/bluetooth/pair-keys/import")
    assert "authorization" not in str(calls[0][1]).lower()
    assert fake_node.requests == []


def test_direct_python_audio_node_selection_keeps_rollback_scope_policy(
    fake_node, tmp_path, monkeypatch
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    monkeypatch.setattr(controller_api, "verify_jwt", lambda _token, _key: {"sub": "reader", "scopes": ["read"]})
    app, state = _build_app(
        fake_node.server_port, tmp_path, global_token=TOKEN,
        auth_enabled=True, mesh_ca=mesh_ca,
    )
    state.nodes[NODE_ID].owner_id = "other-user"
    response = _client(app).get(
        f"/api/v1/audio/nodes?node_id={NODE_ID}",
        headers={"Authorization": "Bearer reader-token"},
    )
    assert response.status_code == 200, response.text
    assert fake_node.requests[-1]["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_bluetooth_pair_key_push_uses_core_gateway_without_node_token(
    fake_node, tmp_path
):
    from types import SimpleNamespace

    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=204, content=b"")

    key = SimpleNamespace(
        adapter_mac="AA:BB:CC:DD:EE:01",
        device_mac="AA:BB:CC:DD:EE:02",
        device_name="headset",
        info_contents="opaque-pairing-data",
    )
    bt = SimpleNamespace(available=True, export_pair_key=lambda _address: key)
    app, state = _build_app(
        fake_node.server_address[1], tmp_path,
        global_token=TOKEN, node_token="node-secret", bt=bt,
    )
    state.core_node_http = node_http

    response = _client(app).post(
        "/api/v1/bluetooth/pair-keys/push-to-node",
        json={"address": key.device_mac, "node_id": NODE_ID},
    )

    assert response.status_code == 200
    assert response.json() == {"ok": True, "address": key.device_mac, "node_id": NODE_ID}
    assert calls == [
        (
            NODE_ID,
            "POST",
            "/bluetooth/pair-keys/import",
            {
                "headers": {"Content-Type": "application/json"},
                "body": (
                    b'{"adapter_mac": "AA:BB:CC:DD:EE:01", '
                    b'"device_mac": "AA:BB:CC:DD:EE:02", '
                    b'"device_name": "headset", '
                    b'"info_contents": "opaque-pairing-data"}'
                ),
                "timeout": 10.0,
            },
        )
    ]
    assert "node-secret" not in response.text


@pytest.mark.parametrize(
    "url,node_path",
    [
        (f"/api/v1/nodes/{NODE_ID}/hardware", "/hardware"),
        (f"/api/v1/nodes/{NODE_ID}/storage", "/storage"),
        (f"/api/v1/nodes/{NODE_ID}/storage/health", "/storage/health"),
        (
            f"/api/v1/nodes/{NODE_ID}/storage/smart?device=/dev/sda",
            "/storage/smart",
        ),
        (f"/api/v1/nodes/{NODE_ID}/apps", "/apps"),
        (f"/api/v1/nodes/{NODE_ID}/self", "/self"),
    ],
)
def test_host_read_proxies_require_read_scope(
    fake_node, tmp_path, monkeypatch, url, node_path
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    denied = client.get(url, headers={"Authorization": "Bearer write-token"})
    allowed = client.get(url, headers={"Authorization": "Bearer read-token"})

    assert denied.status_code == 403, denied.text
    assert allowed.status_code == 200, allowed.text
    assert len(fake_node.requests) == 1
    assert fake_node.requests[0]["path"].startswith(node_path)


@pytest.mark.parametrize(
    "url",
    [
        f"/api/v1/nodes/{NODE_ID}/seats",
        f"/api/v1/nodes/{NODE_ID}/owner",
        f"/api/v1/nodes/{NODE_ID}/sharing",
    ],
)
def test_node_seat_metadata_reads_require_read_scope(
    fake_node, tmp_path, monkeypatch, url
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    denied = client.get(url, headers={"Authorization": "Bearer write-token"})
    allowed = client.get(url, headers={"Authorization": "Bearer read-token"})

    assert denied.status_code == 403, denied.text
    assert allowed.status_code == 200, allowed.text


@pytest.mark.parametrize(
    "url",
    [
        "/api/v1/nodes",
        f"/api/v1/nodes/{NODE_ID}",
        "/api/v1/seats",
    ],
)
def test_fleet_inventory_reads_require_read_scope(
    fake_node, tmp_path, monkeypatch, url
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    denied = client.get(url, headers={"Authorization": "Bearer write-token"})
    allowed = client.get(url, headers={"Authorization": "Bearer read-token"})

    assert denied.status_code == 403, denied.text
    assert allowed.status_code == 200, allowed.text


def test_node_activation_requires_write_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else None
        ),
    )
    app, state = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    url = f"/api/v1/nodes/{NODE_ID}/activate"
    denied = client.post(url, headers={"Authorization": "Bearer read-token"})
    allowed = client.post(url, headers={"Authorization": "Bearer write-token"})

    assert denied.status_code == 403, denied.text
    assert allowed.status_code == 200, allowed.text
    assert state.active_node_id == NODE_ID


@pytest.mark.parametrize(
    "url,node_path",
    [
        (f"/api/v1/nodes/{NODE_ID}/ui/hints", "/ui/hints"),
        (f"/api/v1/nodes/{NODE_ID}/ui/windows", "/ui/windows"),
        (f"/api/v1/nodes/{NODE_ID}/ui/scene", "/ui/scene"),
    ],
)
def test_ui_read_proxies_require_read_scope(
    fake_node, tmp_path, monkeypatch, url, node_path
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    denied = client.get(url, headers={"Authorization": "Bearer write-token"})
    allowed = client.get(url, headers={"Authorization": "Bearer read-token"})

    assert denied.status_code == 403, denied.text
    assert allowed.status_code == 200, allowed.text
    assert len(fake_node.requests) == 1
    assert fake_node.requests[0]["path"].startswith(node_path)


@pytest.mark.parametrize(
    "path,status,code",
    [
        ("media", 501, "usb.unsupported"),
        ("nbd", 503, "usb-unavailable"),
        ("hotplug", 403, "usb-permission-denied"),
    ],
)
def test_usb_observability_preserves_typed_node_errors(
    fake_node, tmp_path, path, status, code
):
    expected = {
        "ok": False,
        "code": code,
        "error": "USB is not available on this node",
        "remediation": "Check node USB configuration.",
    }
    fake_node.responder = lambda _method, _record: (
        status,
        expected,
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/usb/{path}")

    assert response.status_code == status, response.text
    assert response.json() == expected
    assert TOKEN not in response.text


def test_usb_media_start_proxy_forwards_node_local_path_and_options(fake_node, tmp_path):
    request_body = {
        "path": " /srv/images/disk.raw ",
        "function": "mass_storage.usb0",
        "format": "raw",
        "read_only": False,
        "persist_path": "/srv/overlays/disk.cow",
        "persist_on_flush": False,
        "persist_on_stop": True,
        "reload": False,
        "max_transfer_bytes": 512,
        "timeout_ms": 5000,
    }
    expected = {"ok": True, "state": "configured", "function": "usb0"}
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/usb/media/start", json=request_body
    )

    assert response.status_code == 200, response.text
    assert response.json() == expected
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/usb/media/start"
    assert record["body"] == request_body
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_usb_media_stop_proxy_forwards_without_body(fake_node, tmp_path):
    expected = {"ok": True, "state": "stopped"}
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/usb/media/stop"
    )

    assert response.status_code == 200, response.text
    assert response.json() == expected
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/usb/media/stop"
    assert record["body"] == {}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_usb_media_attach_detach_proxies_forward_body_and_node_token(fake_node, tmp_path):
    expected = {"ok": True, "function": "usb0", "media": {"state": "attached"}}
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)
    attach_body = {
        "path": "/srv/images/boot.iso",
        "function": "mass_storage.usb0",
        "read_only": True,
        "cdrom": True,
    }
    attach = client.post(
        f"/api/v1/nodes/{NODE_ID}/usb/media/attach", json=attach_body
    )
    detach_body = {"function": "usb0"}
    detach = client.post(
        f"/api/v1/nodes/{NODE_ID}/usb/media/detach", json=detach_body
    )

    assert attach.status_code == 200, attach.text
    assert attach.json() == expected
    assert detach.status_code == 200, detach.text
    assert detach.json() == expected
    assert [record["path"] for record in fake_node.requests] == [
        "/usb/media/attach",
        "/usb/media/detach",
    ]
    assert [record["body"] for record in fake_node.requests] == [
        attach_body,
        detach_body,
    ]
    assert all(
        record["headers"]["authorization"] == f"Bearer {TOKEN}"
        for record in fake_node.requests
    )


def test_usb_nbd_start_stop_proxies_forward_body_and_node_token(fake_node, tmp_path):
    expected = {"ok": True, "running": True, "export": "media"}
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)
    body = {"path": "/srv/images/disk.raw", "read_only": False, "overlay": True}
    started = client.post(f"/api/v1/nodes/{NODE_ID}/usb/nbd/start", json=body)
    stopped = client.post(f"/api/v1/nodes/{NODE_ID}/usb/nbd/stop")
    assert started.status_code == 200
    assert stopped.status_code == 200
    assert [record["path"] for record in fake_node.requests] == [
        "/usb/nbd/start", "/usb/nbd/stop"
    ]
    assert fake_node.requests[0]["body"] == body
    assert fake_node.requests[1]["body"] == {}
    assert all(record["headers"]["authorization"] == f"Bearer {TOKEN}" for record in fake_node.requests)


@pytest.mark.parametrize(
    "surface,payload,expected_status",
    [
        ("start", b"{", 400),
        ("start", b"[]", 400),
        ("start", b'{"path":"relative.raw"}', 400),
        ("start", b'{"path":"/srv/disk.raw","extra":true}', 400),
        ("start", b'{"path":"/srv/disk.raw","overlay":"yes"}', 400),
        ("start", b'{"path":"/srv/disk.raw","path":"/tmp/other.raw"}', 400),
        ("start", b'{"path":"/srv/disk.raw"}' + b" " * (16 * 1024), 413),
        ("stop", b"{}", 400),
        ("stop", b"x" * (16 * 1024 + 1), 413),
    ],
)
def test_usb_nbd_proxy_rejects_invalid_body(fake_node, tmp_path, surface, payload, expected_status):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/usb/nbd/{surface}",
        content=payload,
        headers={"content-type": "application/json"},
    )
    assert response.status_code == expected_status, response.text
    assert fake_node.requests == []


def test_usb_nbd_controls_preserve_typed_errors(fake_node, tmp_path):
    expected = {
        "ok": False,
        "code": "usb-nbd-not-running",
        "error": "no NBD export is running",
    }
    fake_node.responder = lambda _method, _record: (409, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    response = _client(app).post(f"/api/v1/nodes/{NODE_ID}/usb/nbd/stop")
    assert response.status_code == 409
    assert response.json() == expected


def test_usb_nbd_controls_require_write_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: {"sub": "reader", "scopes": ["read"]}
        if token == "read-token"
        else {"sub": "writer", "scopes": ["read", "write"]}
        if token == "write-token"
        else None,
    )
    app, _ = _build_app(
        fake_node.server_address[1], tmp_path, global_token=TOKEN,
        auth_enabled=True, mesh_ca=mesh_ca,
    )
    client = _client(app)
    start = f"/api/v1/nodes/{NODE_ID}/usb/nbd/start"
    stop = f"/api/v1/nodes/{NODE_ID}/usb/nbd/stop"
    read_headers = {"Authorization": "Bearer read-token"}
    assert client.post(start, json={"path": "/srv/disk.raw"}, headers=read_headers).status_code == 403
    assert client.post(stop, headers=read_headers).status_code == 403


def test_automation_routes_require_matching_scopes(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: {"sub": "reader", "scopes": ["read"]}
        if token == "read-token"
        else {"sub": "writer", "scopes": ["write"]}
        if token == "write-token"
        else None,
    )
    app, _ = _build_app(
        fake_node.server_address[1], tmp_path, global_token=TOKEN,
        auth_enabled=True, mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}

    assert client.post("/api/v1/automation/run", json={"script": "wait"}, headers=read_headers).status_code == 403
    assert client.post("/api/v1/automation/run", json={"script": "wait"}, headers=write_headers).status_code != 403
    assert client.get("/api/v1/automation", headers=write_headers).status_code == 403
    assert client.get("/api/v1/automation", headers=read_headers).status_code != 403
    assert client.get("/api/v1/automation/missing/status", headers=write_headers).status_code == 403
    assert client.get("/api/v1/automation/missing/status", headers=read_headers).status_code != 403
    assert client.post("/api/v1/automation/missing/cancel", headers=read_headers).status_code == 403
    assert client.post("/api/v1/automation/missing/cancel", headers=write_headers).status_code != 403


def test_usb_media_attach_detach_require_write_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    attach_url = f"/api/v1/nodes/{NODE_ID}/usb/media/attach"
    detach_url = f"/api/v1/nodes/{NODE_ID}/usb/media/detach"
    attach_body = {"path": "/srv/images/disk.raw"}
    detach_body = {}
    reader_headers = {"Authorization": "Bearer read-token"}
    denied_attach = client.post(attach_url, json=attach_body, headers=reader_headers)
    denied_detach = client.post(detach_url, json=detach_body, headers=reader_headers)
    writer_headers = {"Authorization": "Bearer write-token"}
    allowed_attach = client.post(attach_url, json=attach_body, headers=writer_headers)
    allowed_detach = client.post(detach_url, json=detach_body, headers=writer_headers)

    assert denied_attach.status_code == 403, denied_attach.text
    assert denied_detach.status_code == 403, denied_detach.text
    assert allowed_attach.status_code == 200, allowed_attach.text
    assert allowed_detach.status_code == 200, allowed_detach.text
    assert [record["path"] for record in fake_node.requests] == [
        "/usb/media/attach",
        "/usb/media/detach",
    ]


def test_usb_media_start_stop_require_write_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    start_url = f"/api/v1/nodes/{NODE_ID}/usb/media/start"
    stop_url = f"/api/v1/nodes/{NODE_ID}/usb/media/stop"
    start_body = {"path": "/srv/images/disk.raw"}
    headers = {"Authorization": "Bearer read-token"}
    denied_start = client.post(start_url, json=start_body, headers=headers)
    denied_stop = client.post(stop_url, headers=headers)
    writer_headers = {"Authorization": "Bearer write-token"}
    allowed_start = client.post(start_url, json=start_body, headers=writer_headers)
    allowed_stop = client.post(stop_url, headers=writer_headers)

    assert denied_start.status_code == 403, denied_start.text
    assert denied_stop.status_code == 403, denied_stop.text
    assert allowed_start.status_code == 200, allowed_start.text
    assert allowed_stop.status_code == 200, allowed_stop.text
    assert [record["path"] for record in fake_node.requests] == [
        "/usb/media/start",
        "/usb/media/stop",
    ]


@pytest.mark.parametrize(
    "payload,expected_status",
    [
        (b"{", 400),
        (b"[]", 400),
        (b"{}", 400),
        (b'{"path":null}', 400),
        (b'{"path":"relative.raw"}', 400),
        (b'{"path":"/srv/disk\\u0000.raw"}', 400),
        (b'{"path":"/srv/disk.raw","other":1}', 400),
        (b'{"path":"/srv/disk.raw","read_only":"false"}', 400),
        (b'{"path":"/srv/disk.raw","max_transfer_bytes":true}', 400),
        (b'{"path":"/srv/disk.raw","persist_path":4}', 400),
        (b'{"path":"/srv/disk.raw","reload":null}', 400),
        (b'{"path":"/srv/disk.raw","persist_path":"relative.cow","read_only":false}', 400),
        (b'{"path":"/srv/disk.raw"}' + b" " * (16 * 1024), 413),
    ],
)
def test_usb_media_start_proxy_rejects_invalid_body(
    fake_node, tmp_path, payload, expected_status
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/usb/media/start",
        content=payload,
        headers={"content-type": "application/json"},
    )

    assert response.status_code == expected_status, response.text
    assert fake_node.requests == []


@pytest.mark.parametrize(
    "surface,payload,expected_status",
    [
        ("attach", b"{", 400),
        ("attach", b"[]", 400),
        ("attach", b"{}", 400),
        ("attach", b'{"path":null}', 400),
        ("attach", b'{"path":"relative.iso"}', 400),
        ("attach", b'{"path":"/srv/disk\\u0000.iso"}', 400),
        ("attach", b'{"path":"/srv/disk.iso","extra":true}', 400),
        ("attach", b'{"path":"/srv/disk.iso","function":4}', 400),
        ("attach", b'{"path":"/srv/disk.iso","read_only":1}', 400),
        ("attach", b'{"path":"/srv/disk.iso","cdrom":"true"}', 400),
        ("attach", b'{"path":"/srv/disk.iso","path":"/tmp/other.iso"}', 400),
        ("attach", b'{"path":"/srv/"}' + b" " * (16 * 1024), 413),
        ("detach", b"{", 400),
        ("detach", b"[]", 400),
        ("detach", b'{"extra":true}', 400),
        ("detach", b'{"function":4}', 400),
        ("detach", b'{"function":"usb0","function":"usb1"}', 400),
        ("detach", b"{}" + b" " * (16 * 1024), 413),
    ],
)
def test_usb_media_attach_detach_proxy_rejects_invalid_body(
    fake_node, tmp_path, surface, payload, expected_status
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/usb/media/{surface}",
        content=payload,
        headers={"content-type": "application/json"},
    )

    assert response.status_code == expected_status, response.text
    assert fake_node.requests == []


def test_ocr_trigger_and_vision_reads_require_read_scope(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        1,
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}

    # The providers are absent in this fake app, so an authorized request
    # reaches the typed 503 while a write-only token is rejected first.
    for url, kwargs in (
        ("/api/v1/ocr/triggers", {}),
        ("/api/v1/vision/detect", {"json": {"node_id": "missing"}}),
    ):
        if kwargs:
            allowed = client.post(url, headers=read_headers, **kwargs)
            denied = client.post(url, headers=write_headers, **kwargs)
        else:
            allowed = client.get(url, headers=read_headers)
            denied = client.get(url, headers=write_headers)
        assert allowed.status_code in (404, 500, 503), allowed.text
        assert denied.status_code == 403, denied.text


def test_control_surface_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["read", "write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        0,
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}

    assert client.get("/api/v1/controls", headers=read_headers).status_code == 200
    assert client.get("/api/v1/controls", headers=write_headers).status_code == 200
    assert client.post(
        "/api/v1/controls/action", json={}, headers=read_headers
    ).status_code == 403
    assert client.post(
        "/api/v1/controls/action", json={}, headers=write_headers
    ).status_code == 503
    assert client.post(
        "/api/v1/controls/hotkey", json={}, headers=read_headers
    ).status_code == 403
    assert client.post(
        "/api/v1/controls/hotkey", json={}, headers=write_headers
    ).status_code == 200


@pytest.mark.parametrize(
    "body,expected_status",
    [
        (b'{"unexpected":true}', 400),
        (b"x" * (16 * 1024 + 1), 413),
    ],
)
def test_usb_media_stop_proxy_rejects_request_body(
    fake_node, tmp_path, body, expected_status
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/usb/media/stop",
        content=body,
        headers={"content-type": "application/json"},
    )

    assert response.status_code == expected_status, response.text
    assert fake_node.requests == []


@pytest.mark.parametrize(
    "path,status,code",
    [
        ("start", 400, "usb-invalid-media-path"),
        ("stop", 409, "usb-media-not-running"),
        ("attach", 400, "usb-invalid-media-path"),
        ("detach", 503, "usb-not-configured"),
    ],
)
def test_usb_media_controls_preserve_typed_errors(fake_node, tmp_path, path, status, code):
    expected = {
        "ok": False,
        "code": code,
        "error": "USB media operation is unavailable",
        "remediation": "Check the node USB media state.",
    }
    fake_node.responder = lambda _method, _record: (status, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)
    response = (
        client.post(
            f"/api/v1/nodes/{NODE_ID}/usb/media/start",
            json={"path": "/srv/images/disk.raw"},
        )
        if path in {"start", "attach"}
        else client.post(
            f"/api/v1/nodes/{NODE_ID}/usb/media/{path}", json={}
        )
        if path == "detach"
        else client.post(f"/api/v1/nodes/{NODE_ID}/usb/media/stop")
    )

    assert response.status_code == status, response.text
    assert response.json() == expected
    assert TOKEN not in response.text


def _setup_reply(record, session_id):
    admission = record["body"]["admission"]
    plan = admission["plan"]
    return 201, {
        "session": {"id": session_id, "state": "pending_consent"},
        "setup": {"feedback": {
            "request_id": plan["request_id"], "plan_id": plan["plan_id"],
            "alternative_id": admission["alternative_id"], "session_id": session_id,
            "session_state": "pending_consent",
        }},
    }, "application/json"


def test_setup_plan_is_server_owned_and_bound_to_registered_target(fake_node, tmp_path):
    from datetime import datetime, timezone

    target = {"scope": "controller-native", "resource_id": NODE_ID}
    observation = {
        "source": "node-native-session", "scope": target["scope"], "status": "complete",
        "observed_at": datetime.now(timezone.utc).isoformat(), "max_age_seconds": 120, "revision": "r1",
    }
    binding = {"target": target, "observation": observation, "route_id": "native-quic:x11-0",
               "capture_id": "x11-0", "capture_name": "X11", "interaction": None, "browser": False}

    def respond(method, _record):
        if method == "GET":
            return 200, binding, "application/json"
        return _setup_reply(_record, "first")

    fake_node.responder = respond
    app, state = _build_app(fake_node.server_port, tmp_path, node_token=TOKEN)
    client = _client(app)
    base = f"/api/v1/nodes/{NODE_ID}/setup-plans"
    choices = {"source": "controller", "control": False, "audio": False, "microphone": False,
               "clipboard": False, "quality": {"max_fps": 30, "max_bitrate_kbps": 2000}, "ttl_seconds": 600}
    assert client.post(base, json={**choices, "grants": ["control"]}).status_code == 400
    assert client.post(base, json={**choices, "source": "other"}).status_code == 422
    assert client.post(base, json={**choices, "control": True}).status_code == 409
    preview = client.post(base, json=choices)
    assert preview.status_code == 200, preview.text
    plan = preview.json()["plan"]
    assert plan["required_grants"] == ["view"]
    assert plan["alternatives"][0]["interaction"] is None
    assert [item["method"] for item in fake_node.requests] == ["GET", "GET"]
    accept = f"{base}/{plan['plan_id']}/accept"
    select = {"alternative_id": "direct-native"}
    assert client.post(accept, json={**select, "plan": plan}).status_code == 400
    assert client.post(accept, json={"alternative_id": "substitute"}).status_code == 409
    state.nodes[NODE_ID].api_port += 1
    assert client.post(accept, json=select).status_code == 409
    state.nodes[NODE_ID].api_port -= 1
    for _ in range(2):
        assert client.post(accept, json=select).status_code == 201
    request, retry = fake_node.requests[-2:]
    assert request == retry
    assert request["headers"]["authorization"] == f"Bearer {TOKEN}"
    assert request["body"]["admission"]["plan"] == plan
    spec = request["body"]["spec"]
    assert spec["tracks"][0]["source_id"] == "x11-0"
    assert spec["input"]["keyboard"] is False
    assert "permissions" not in spec and "grants" not in spec


def test_setup_replacement_binds_owned_source_and_never_proxies_local_action(fake_node, tmp_path):
    from datetime import datetime, timezone

    principal = "operator"
    owner = {"session": {"id": "original", "spec": {"principal": principal}}, "setup": {"owns_input": True}}
    target = {"scope": "controller-native", "resource_id": NODE_ID}
    binding = {"target": target, "route_id": "webtransport:x11", "capture_id": "x11",
               "capture_name": "X11", "browser": True, "interaction": {"resource": target, "endpoint_id": "input"},
               "observation": {"scope": target["scope"], "source": "node-native-session", "status": "complete",
                               "observed_at": datetime.now(timezone.utc).isoformat(), "max_age_seconds": 120, "revision": "r1"}}

    def respond(method, request):
        if method == "POST":
            if sum(r["method"] == "POST" for r in fake_node.requests) == 1:
                return 504, {}, "application/json"
            return _setup_reply(request, "replacement")
        return 200, owner if request["path"].endswith("/original") else binding, "application/json"

    fake_node.responder = respond
    app, _ = _build_app(fake_node.server_port, tmp_path, node_token=TOKEN)

    # Use the controller's unauthenticated fixture identity, which still must own the source.
    client = _client(app)
    base = f"/api/v1/nodes/{NODE_ID}"
    choices = {"source": "controller", "control": True, "audio": False, "microphone": False,
               "clipboard": False, "quality": {"max_fps": 30, "max_bitrate_kbps": 2000},
               "ttl_seconds": 600, "expected_input_owner": "original"}
    assert client.post(f"{base}/setup-plans", json=choices).status_code == 403
    owner["session"]["spec"]["principal"] = "none:testclient"
    owner["setup"]["owns_input"] = False
    assert client.post(f"{base}/setup-plans", json=choices).status_code == 409
    owner["setup"]["owns_input"] = True
    preview = client.post(f"{base}/setup-plans", json=choices)
    assert preview.status_code == 200, preview.text
    accept = f"{base}/setup-plans/{preview.json()['plan']['plan_id']}/accept"
    assert client.post(accept, json={"alternative_id": "direct-native", "expected_input_owner": "different"}).status_code == 400
    lost = client.post(accept, json={"alternative_id": "direct-native"})
    assert lost.status_code == 504 and "same plan" in lost.text
    for _ in range(2):
        assert client.post(accept, json={"alternative_id": "direct-native"}).status_code == 201
    assert fake_node.requests[-1] == fake_node.requests[-2] == fake_node.requests[-3]
    assert fake_node.requests[-1]["body"]["admission"]["plan"]["required_grants"] == ["view", "control"]
    assert fake_node.requests[-1]["body"]["admission"]["expected_input_owner"] == "original"
    assert client.post(f"{base}/sessions/replacement/handoff", json={}).status_code in {404, 405}
    assert all("/local/" not in request["path"] for request in fake_node.requests)


def test_setup_plan_rejects_stale_observation(fake_node, tmp_path):
    from datetime import datetime, timedelta, timezone

    fake_node.responder = lambda *_: (200, {
        "target": {"scope": "controller-native", "resource_id": NODE_ID},
        "observation": {"status": "complete", "scope": "controller-native", "source": "node-native-session",
                        "revision": "old", "max_age_seconds": 120,
                        "observed_at": (datetime.now(timezone.utc) - timedelta(minutes=3)).isoformat()},
        "route_id": "native-quic:x11-0", "capture_id": "x11-0", "capture_name": "X11", "browser": False,
    }, "application/json")
    app, _ = _build_app(fake_node.server_port, tmp_path, node_token=TOKEN)
    response = _client(app).post(f"/api/v1/nodes/{NODE_ID}/setup-plans", json={
        "source": "controller", "control": False, "audio": False, "microphone": False, "clipboard": False,
        "quality": {"max_fps": 30, "max_bitrate_kbps": 2000}, "ttl_seconds": 600,
    })
    assert response.status_code == 409
    assert "stale" in response.json()["details"]["residuals"][0]["reason"]


def test_setup_shell_opens_for_login_but_setup_api_stays_authenticated(fake_node, tmp_path, monkeypatch):
    module_root = tmp_path / "controller"
    static = module_root / "static" / "ui"
    static.mkdir(parents=True)
    (static / "index.html").write_text("<html>Setup entry</html>")
    monkeypatch.setattr(controller_api, "__file__", str(module_root / "api.py"))
    app, _ = _build_app(fake_node.server_port, tmp_path, auth_enabled=True)
    client = _client(app)
    assert client.get("/ui/setup").text == "<html>Setup entry</html>"
    assert client.post(f"/api/v1/nodes/{NODE_ID}/setup-plans", json={}).status_code == 401
    assert fake_node.requests == []


def test_native_session_availability_requires_transport_and_uses_node_token(fake_node, tmp_path):
    fake_node.responder = lambda _method, record: (
        200,
        {"endpoint": "quic://127.0.0.1:7443"},
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/session-availability")

    assert response.status_code == 200, response.text
    assert response.json() == {"available": True}
    record = fake_node.requests[-1]
    assert record["path"] == "/api/v1/transport"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_native_session_availability_explains_missing_transport(fake_node, tmp_path):
    fake_node.responder = lambda _method, _record: (
        503,
        {"error": "No native transport endpoint is configured"},
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/session-availability")

    assert response.status_code == 200, response.text
    assert response.json() == {
        "available": False,
        "message": (
            "This computer is not ready to accept a remote session. "
            "Its native session connection needs to be enabled first."
        ),
    }


def test_native_session_availability_requires_node_use_permission(
    fake_node, tmp_path, monkeypatch
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "no-node-access", "scopes": ["read"]}
            if token == "signed-in-read-token"
            else None
        ),
    )
    app, state = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    state.nodes[NODE_ID].owner_id = "node-owner"
    response = _client(app).get(
        f"/api/v1/nodes/{NODE_ID}/session-availability",
        headers={"Authorization": "Bearer signed-in-read-token"},
    )

    assert response.status_code == 403, response.text
    assert response.json()["detail"] == "Use permission required for this node"
    assert fake_node.requests == []


def test_native_session_creation_is_rejected_before_target_consent_without_transport(
    fake_node, tmp_path
):
    def responder(_method, record):
        if record["path"] == "/api/v1/transport":
            return 503, {"error": "No native transport endpoint is configured"}, "application/json"
        return 201, {"session": {"id": "should-not-exist"}}, "application/json"

    fake_node.responder = responder
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(f"/api/v1/nodes/{NODE_ID}/sessions", json={})

    assert response.status_code == 503, response.text
    assert "native session connection needs to be enabled" in response.json()["detail"]
    assert [record["path"] for record in fake_node.requests] == ["/api/v1/transport"]


def test_native_session_creation_checks_transport_and_derives_controller_identity(
    fake_node, tmp_path
):
    def responder(_method, record):
        if record["path"] == "/api/v1/transport":
            return 200, {"endpoint": "quic://127.0.0.1:7443"}, "application/json"
        return 201, {
            "session": {
                "id": "session-1",
                "principal": record["body"]["principal"],
            },
            "aperture": {"effective": {"permissions": ["view"]}},
        }, "application/json"

    fake_node.responder = responder
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/sessions",
        json={
            "tracks": [{"track_id": "screen0", "kind": "capture"}],
            "quality": {"max_fps": 24, "max_bitrate_kbps": 4000},
        },
    )

    assert response.status_code == 201, response.text
    assert response.json()["session"]["principal"] == "none:testclient"
    assert [record["path"] for record in fake_node.requests] == [
        "/api/v1/transport",
        "/api/v1/sessions",
    ]
    created = fake_node.requests[-1]
    assert created["body"]["client_id"] == "controller:none:testclient"
    assert created["body"]["quality"] == {"max_fps": 24, "max_bitrate_kbps": 4000}
    assert created["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_native_session_creation_rejects_unsupported_quality_values(fake_node, tmp_path):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/sessions",
        json={"quality": {"max_fps": 60}},
    )

    assert response.status_code == 400, response.text
    assert response.json()["detail"] == "quality.max_fps must be 15, 24, or 30"
    assert fake_node.requests == []


def test_native_session_creation_rejects_unsupported_bitrate_values(fake_node, tmp_path):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/sessions",
        json={"quality": {"max_bitrate_kbps": 10000}},
    )

    assert response.status_code == 400, response.text
    assert response.json()["detail"] == "quality.max_bitrate_kbps must be 1000, 2000, or 4000"
    assert fake_node.requests == []


def test_apps_proxy_forwards_limit_to_the_node(fake_node, tmp_path):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)

    response = client.get(f"/api/v1/nodes/{NODE_ID}/apps?limit=7")

    assert response.status_code == 200, response.text
    record = fake_node.requests[-1]
    assert record["path"].startswith("/apps?limit=7")
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"

    client.get(f"/api/v1/nodes/{NODE_ID}/apps?limit=1000")
    assert fake_node.requests[-1]["path"].startswith("/apps?limit=100")


def test_app_control_routes_require_write_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    headers_read = {"Authorization": "Bearer read-token"}
    headers_write = {"Authorization": "Bearer write-token"}
    for action in ("terminate", "signal", "suspend", "resume"):
        url = f"/api/v1/nodes/{NODE_ID}/apps/4242/{action}"
        denied = client.post(url, headers=headers_read)
        allowed = client.post(url, headers=headers_write)
        assert denied.status_code == 403, denied.text
        assert allowed.status_code == 200, allowed.text

    assert [record["path"] for record in fake_node.requests] == [
        f"/apps/4242/{action}" for action in ("terminate", "signal", "suspend", "resume")
    ]


def test_audio_output_mutations_require_write_scope(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        1,
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    listed = client.get("/api/v1/audio/outputs", headers=read_headers)
    denied_list = client.get("/api/v1/audio/outputs", headers=write_headers)
    assert listed.status_code == 200, listed.text
    assert denied_list.status_code == 403, denied_list.text
    for path in ("enable", "disable"):
        url = f"/api/v1/audio/outputs/{path}"
        denied = client.post(url, json={"output_id": "local"}, headers=read_headers)
        allowed = client.post(url, json={"output_id": "local"}, headers=write_headers)
        assert denied.status_code == 403, denied.text
        assert allowed.status_code == 503, allowed.text


def test_app_control_proxies_forward_exact_pid_body_and_typed_errors(fake_node, tmp_path):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)

    response = client.post(
        f"/api/v1/nodes/{NODE_ID}/apps/4242/terminate",
        json={"start_time": 12345, "confirm": False},
    )
    assert response.status_code == 200, response.text
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"].startswith("/apps/4242/terminate")
    assert record["body"] == {"start_time": 12345, "confirm": False}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"

    signal_body = {"signal": "KILL", "start_time": 12345, "confirm": True}
    response = client.post(
        f"/api/v1/nodes/{NODE_ID}/apps/4242/signal", json=signal_body
    )
    assert response.status_code == 200, response.text
    record = fake_node.requests[-1]
    assert record["path"].startswith("/apps/4242/signal")
    assert record["body"] == signal_body
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"

    typed = {
        "ok": False,
        "available": False,
        "code": "apps.own-process",
        "error": "pid 4242 belongs to the ozma-node process tree and is never signalled",
    }
    fake_node.responder = lambda _method, _record: (
        403,
        typed,
        "application/json",
    )
    response = client.post(
        f"/api/v1/nodes/{NODE_ID}/apps/4242/signal", json=signal_body
    )
    assert response.status_code == 403, response.text
    assert response.json() == typed
    record = fake_node.requests[-1]
    assert record["path"].startswith("/apps/4242/signal")
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def _typed_unsupported(capability: str, surface: str) -> dict:
    return {
        "ok": False,
        "code": f"{capability}.unsupported",
        "surface": surface,
        "capability": capability,
        "supported": False,
        "reason": f"{capability} is not implemented on this node",
        "error": f"{capability} is not implemented on this node",
        "python_reference": "node/provider.py",
        "remediation": "use the Python node or a real provider",
    }


SURFACE_PROXY_CASES = [
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/rpa/screen",
        None,
        "/api/v1/rpa/screen",
        "rpa",
        "/api/v1/rpa/*",
    ),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/rpa/screenshot",
        None,
        "/api/v1/rpa/screenshot",
        "rpa",
        "/api/v1/rpa/*",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/rpa/key",
        {"key": "enter"},
        "/api/v1/rpa/key",
        "rpa",
        "/api/v1/rpa/*",
    ),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/current",
        None,
        "/current",
        "current",
        "/current",
    ),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/current/history",
        None,
        "/current/history",
        "current",
        "/current",
    ),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/sensors",
        None,
        "/sensors",
        "sensors",
        "/sensors/*",
    ),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/sensors/history",
        None,
        "/sensors/history",
        "sensors",
        "/sensors/*",
    ),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/sensors/metrics",
        None,
        "/sensors/metrics",
        "sensors",
        "/sensors/*",
    ),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/rgb/state",
        None,
        "/rgb/state",
        "rgb",
        "/rgb/*",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/rgb/set",
        {"color": [1, 2, 3]},
        "/rgb/set",
        "rgb",
        "/rgb/*",
    ),
    (
        "post",
        f"/api/v1/nodes/{NODE_ID}/rgb/off",
        {},
        "/rgb/off",
        "rgb",
        "/rgb/*",
    ),
    (
        "get",
        f"/api/v1/backup/nodes/{NODE_ID}/snapshots",
        None,
        "/backup/snapshots",
        "backup",
        "/backup/*",
    ),
    (
        "post",
        f"/api/v1/backup/nodes/{NODE_ID}/run",
        {"mode": "smart"},
        "/backup/run",
        "backup",
        "/backup/*",
    ),
    (
        "get",
        f"/api/v1/nodes/{NODE_ID}/ui/hints",
        None,
        "/ui/hints",
        "ui_windows",
        "/ui/windows",
    ),
]


@pytest.mark.parametrize(
    "method,url,body,node_path,capability,surface", SURFACE_PROXY_CASES
)
def test_controller_only_surface_proxies_preserve_typed_unsupported(
    fake_node, tmp_path, method, url, body, node_path, capability, surface
):
    expected = _typed_unsupported(capability, surface)
    fake_node.responder = lambda _method, _record: (
        501,
        expected,
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)

    response = client.get(url) if method == "get" else client.post(url, json=body)

    assert response.status_code == 501, response.text
    assert response.json() == expected
    assert response.headers["content-type"].startswith("application/json")
    record = fake_node.requests[-1]
    assert record["path"].startswith(node_path)
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_rpa_click_element_proxy_forwards_body_and_preserves_typed_errors(
    fake_node, tmp_path
):
    request_body = {
        "id": "submit-btn",
        "label": "Submit Order",
        "role": "button",
        "button": "right",
    }
    typed_error = {
        "ok": False,
        "code": "element-not-found",
        "error": "no visible element matched the selector",
        "remediation": "refresh the scene and use a visible element selector",
    }
    fake_node.responder = lambda _method, _record: (
        404,
        typed_error,
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/rpa/click_element", json=request_body
    )

    assert response.status_code == 404, response.text
    assert response.json() == typed_error
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/api/v1/rpa/click_element"
    assert record["body"] == request_body
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"
    assert TOKEN not in response.text


def test_rpa_click_element_rejects_malformed_or_non_object_json(
    fake_node, tmp_path
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)
    url = f"/api/v1/nodes/{NODE_ID}/rpa/click_element"

    malformed = client.post(
        url, content=b"{", headers={"content-type": "application/json"}
    )
    assert malformed.status_code == 400
    assert malformed.json()["detail"] == (
        "RPA click_element body must be valid JSON"
    )

    non_object = client.post(url, json=["submit-btn"])
    assert non_object.status_code == 400
    assert non_object.json()["detail"] == (
        "RPA click_element body must be a JSON object"
    )
    assert fake_node.requests == []


def test_rpa_click_element_requires_write_scope(
    fake_node, tmp_path, monkeypatch
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    url = f"/api/v1/nodes/{NODE_ID}/rpa/click_element"
    body = {"label": "Submit"}

    denied = client.post(
        url, json=body, headers={"Authorization": "Bearer read-token"}
    )
    assert denied.status_code == 403, denied.text
    assert fake_node.requests == []

    allowed = client.post(
        url, json=body, headers={"Authorization": "Bearer write-token"}
    )
    assert allowed.status_code == 200, allowed.text
    assert fake_node.requests[-1]["body"] == body


@pytest.mark.parametrize(
    "method,path,body,required_scope",
    [
        ("get", f"/api/v1/nodes/{NODE_ID}/rpa/screen", None, "read"),
        ("get", f"/api/v1/nodes/{NODE_ID}/rpa/screenshot", None, "read"),
        ("post", f"/api/v1/nodes/{NODE_ID}/rpa/screenshot", None, "read"),
        ("post", f"/api/v1/nodes/{NODE_ID}/rpa/ocr", None, "read"),
        ("post", f"/api/v1/nodes/{NODE_ID}/rpa/key", {}, "write"),
        ("post", f"/api/v1/nodes/{NODE_ID}/wol", {}, "write"),
    ],
)
def test_rpa_and_wol_routes_require_expected_scope(
    fake_node, tmp_path, monkeypatch, method, path, body, required_scope
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    denied_token = "write-token" if required_scope == "read" else "read-token"
    allowed_token = "read-token" if required_scope == "read" else "write-token"
    call = getattr(client, method)
    kwargs = {"headers": {"Authorization": f"Bearer {denied_token}"}}
    if body is not None:
        kwargs["json"] = body
    denied = call(path, **kwargs)
    assert denied.status_code == 403, denied.text
    kwargs["headers"] = {"Authorization": f"Bearer {allowed_token}"}
    allowed = call(path, **kwargs)
    assert allowed.status_code != 403, allowed.text


@pytest.mark.parametrize(
    "url,node_path,code",
    [
        (f"/api/v1/nodes/{NODE_ID}/storage", "/storage", "storage.proc-unavailable"),
        (f"/api/v1/nodes/{NODE_ID}/apps", "/apps", "apps.proc-unavailable"),
        (f"/api/v1/nodes/{NODE_ID}/self", "/self", "self.proc-unavailable"),
    ],
)
def test_host_surface_proxies_preserve_typed_errors(
    fake_node, tmp_path, url, node_path, code
):
    expected = {
        "ok": False,
        "available": False,
        "code": code,
        "error": "procfs is not readable",
    }
    fake_node.responder = lambda _method, _record: (
        503,
        expected,
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(url)

    assert response.status_code == 503, response.text
    assert response.json() == expected
    record = fake_node.requests[-1]
    assert record["path"].startswith(node_path)
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_storage_health_and_smart_proxies_forward_bounds_and_preserve_typed_errors(
    fake_node, tmp_path
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)

    response = client.get(
        f"/api/v1/nodes/{NODE_ID}/storage/health?serials=true&attributes=true"
    )
    assert response.status_code == 200, response.text
    record = fake_node.requests[-1]
    assert record["path"].startswith("/storage/health?serials=true&attributes=true")
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"

    response = client.get(
        f"/api/v1/nodes/{NODE_ID}/storage/smart",
        params={"device": "/dev/nvme0n1", "serials": "true"},
    )
    assert response.status_code == 200, response.text
    record = fake_node.requests[-1]
    assert record["path"].startswith("/storage/smart?device=%2Fdev%2Fnvme0n1")
    assert "serials=true" in record["path"]
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"

    invalid = {
        "ok": False,
        "available": False,
        "code": "storage.invalid-device",
        "error": "the device must name one block device as /dev/<name>",
    }
    fake_node.responder = lambda _method, _record: (400, invalid, "application/json")
    response = client.get(
        f"/api/v1/nodes/{NODE_ID}/storage/smart?device=/dev/../etc/passwd"
    )
    assert response.status_code == 400, response.text
    assert response.json() == invalid
    record = fake_node.requests[-1]
    assert record["path"].startswith("/storage/smart")
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"

    unavailable = {
        "ok": False,
        "available": False,
        "code": "storage.smart-unavailable",
        "error": "smartctl was not found on PATH",
    }
    fake_node.responder = lambda _method, _record: (
        503,
        unavailable,
        "application/json",
    )
    response = client.get(f"/api/v1/nodes/{NODE_ID}/storage/smart?device=/dev/sda")
    assert response.status_code == 503, response.text
    assert response.json() == unavailable


def test_rpa_screenshot_still_returns_real_jpeg_bytes(fake_node, tmp_path):
    fake_node.responder = lambda _method, _record: (200, JPEG, "image/jpeg")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/rpa/screenshot")

    assert response.status_code == 200, response.text
    assert response.headers["content-type"].startswith("image/jpeg")
    assert response.content == JPEG
    record = fake_node.requests[-1]
    assert record["path"] == "/api/v1/rpa/screenshot"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_rpa_screenshot_uses_scoped_gateway_and_fixes_success_mime(
    fake_node, tmp_path
):
    calls = []

    async def gateway(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return JPEG

    app, state = _build_app(
        fake_node.server_address[1], tmp_path,
        global_token=TOKEN, node_token="node-secret",
    )
    state.core_node_gateway_request = gateway

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/rpa/screenshot")

    assert response.status_code == 200
    assert response.headers["content-type"].startswith("image/jpeg")
    assert response.content == JPEG
    assert calls == [
        (
            NODE_ID,
            "GET",
            "/api/v1/rpa/screenshot",
            {
                "path_prefix": "/api/v1/rpa/screenshot",
                "purpose": "rpa-screenshot",
                "timeout": 10.0,
            },
        )
    ]
    assert fake_node.requests == []


def test_display_read_returns_node_outputs_and_uses_the_bearer_token(
    fake_node, tmp_path
):
    fake_node.responder = lambda method, record: (
        200,
        {
            "ok": True,
            "display_outputs": [
                {"index": 0, "name": "Console_0", "capture_source_id": "dbus0"},
                {"index": 1, "name": "Console_1", "capture_source_id": ""},
            ],
            "display_capture": {
                "active_console": 0,
                "provider": "dbus",
                "limitation": "only Console_0 has a live capture source",
            },
        },
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/display")

    assert response.status_code == 200, response.text
    assert response.json()["display_capture"]["active_console"] == 0
    assert response.json()["display_outputs"][1]["capture_source_id"] == ""
    record = fake_node.requests[-1]
    assert record["path"] == "/api/v1/connection"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_display_select_updates_cached_outputs_after_node_success(fake_node, tmp_path):
    switched = [
        {"index": 0, "name": "Console_0", "capture_source_id": ""},
        {"index": 1, "name": "Console_1", "capture_source_id": "dbus0"},
    ]
    fake_node.responder = lambda method, record: (
        200,
        {
            "ok": True,
            "active_console": 1,
            "previous_console": 0,
            "display_outputs": switched,
            "display_capture": {"active_console": 1, "provider": "dbus"},
            "changed": True,
            "restarted": {"hls": True, "webrtc": False},
        },
        "application/json",
    )
    app, state = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/display/select", json={"index": 1}
    )

    assert response.status_code == 200, response.text
    assert response.json()["active_console"] == 1
    assert state.nodes[NODE_ID].display_outputs == switched
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/display/select"
    assert record["body"] == {"index": 1}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_snapshot_proxy_forwards_a_console_query(fake_node, tmp_path):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(
        f"/api/v1/streams/{NODE_ID}/snapshot", params={"console": "Console_1"}
    )

    assert response.status_code == 200, response.text
    assert response.headers["content-type"] == "image/jpeg"
    record = fake_node.requests[-1]
    assert record["path"] == "/display/snapshot?console=Console_1"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_snapshot_proxy_uses_scoped_gateway_without_forwarding_node_token(
    fake_node, tmp_path
):
    calls = []

    async def gateway(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return JPEG

    app, state = _build_app(
        fake_node.server_address[1], tmp_path,
        global_token=TOKEN, node_token="node-secret",
    )
    state.core_node_gateway_request = gateway

    response = _client(app).get(
        f"/api/v1/streams/{NODE_ID}/snapshot", params={"console": "Console_1"}
    )

    assert response.status_code == 200
    assert response.headers["content-type"] == "image/jpeg"
    assert response.content == JPEG
    assert calls == [
        (
            NODE_ID,
            "GET",
            "/display/snapshot?console=Console_1",
            {
                "path_prefix": "/display/snapshot",
                "purpose": "stream-snapshot",
                "timeout": 10.0,
            },
        )
    ]
    assert fake_node.requests == []


def test_remote_screenshot_uses_scoped_gateway_without_node_token(
    fake_node, tmp_path
):
    calls = []

    async def gateway(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return JPEG

    app, state = _build_app(
        fake_node.server_address[1], tmp_path,
        global_token=TOKEN, node_token="node-secret",
    )
    state.core_node_gateway_request = gateway

    response = _client(app).get(f"/api/v1/remote/{NODE_ID}/screenshot")

    assert response.status_code == 200
    assert response.headers["content-type"] == "image/jpeg"
    assert response.headers["content-disposition"] == f'inline; filename="{NODE_ID}.jpg"'
    assert response.content == JPEG
    assert calls == [
        (
            NODE_ID,
            "GET",
            "/display/snapshot",
            {
                "path_prefix": "/display/snapshot",
                "purpose": "remote-screenshot",
                "timeout": 5.0,
            },
        )
    ]
    assert fake_node.requests == []


def test_remote_screenshot_gateway_failure_does_not_fall_back_to_node_token(
    fake_node, tmp_path
):
    async def gateway(*_args, **_kwargs):
        raise RuntimeError("core gateway unavailable")

    app, state = _build_app(
        fake_node.server_address[1], tmp_path,
        global_token=TOKEN, node_token="node-secret",
    )
    state.core_node_gateway_request = gateway

    response = _client(app).get(f"/api/v1/remote/{NODE_ID}/screenshot")

    assert response.status_code == 503
    assert fake_node.requests == []
    assert "node-secret" not in response.text


def test_display_info_proxy_forwards_a_console_query(fake_node, tmp_path):
    fake_node.responder = lambda method, record: (
        200,
        {
            "ok": True,
            "console": 1,
            "active": False,
            "source_id": "dbus0",
            "width": 1280,
            "height": 1024,
            "snapshot_available": True,
        },
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(
        f"/api/v1/nodes/{NODE_ID}/display/info", params={"console": "1"}
    )

    assert response.status_code == 200, response.text
    assert response.json()["console"] == 1
    record = fake_node.requests[-1]
    assert record["path"] == "/display/info?console=1"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_display_routes_require_matching_scopes(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["read", "write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}

    for url in (
        f"/api/v1/nodes/{NODE_ID}/display",
        f"/api/v1/nodes/{NODE_ID}/display/info",
    ):
        assert client.get(url, headers=read_headers).status_code == 200
        assert client.get(url, headers=write_headers).status_code == 200

    select_url = f"/api/v1/nodes/{NODE_ID}/display/select"
    assert client.post(select_url, json={"index": 0}, headers=read_headers).status_code == 403
    assert client.post(select_url, json={"index": 0}, headers=write_headers).status_code == 200


def test_display_select_preserves_single_head_409_without_updating_state(
    fake_node, tmp_path
):
    original = [
        {"index": 0, "name": "Console_0", "capture_source_id": "vnc0"},
        {"index": 1, "name": "Console_1", "capture_source_id": ""},
    ]
    fake_node.responder = lambda method, record: (
        409,
        {
            "ok": False,
            "code": "conflict",
            "error": "the vnc capture provider exposes one default console",
        },
        "application/json",
    )
    app, state = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    state.nodes[NODE_ID].display_outputs = original

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/display/select", json={"index": 1}
    )

    assert response.status_code == 409
    assert response.json()["code"] == "conflict"
    assert state.nodes[NODE_ID].display_outputs == original


@pytest.mark.parametrize("action", ["pause", "resume"])
def test_power_pause_and_resume_actions_are_propagated(fake_node, tmp_path, action):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)

    response = client.post(f"/api/v1/nodes/{NODE_ID}/power/{action}", json={})

    assert response.status_code == 200, response.text
    assert response.json() == {"ok": True}
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == f"/power/{action}"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_power_current_and_rgb_proxies_require_matching_scopes(
    fake_node, tmp_path, monkeypatch
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-only-token"
            else {"sub": "writer", "scopes": ["read", "write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}

    read_urls = [
        f"/api/v1/nodes/{NODE_ID}/power/state",
        f"/api/v1/nodes/{NODE_ID}/pd/state",
        f"/api/v1/nodes/{NODE_ID}/current",
        f"/api/v1/nodes/{NODE_ID}/current/history",
        f"/api/v1/nodes/{NODE_ID}/sensors",
        f"/api/v1/nodes/{NODE_ID}/sensors/history",
        f"/api/v1/nodes/{NODE_ID}/sensors/metrics",
        f"/api/v1/nodes/{NODE_ID}/rgb/state",
    ]
    for url in read_urls:
        denied = client.get(url, headers={"Authorization": "Bearer write-only-token"})
        allowed = client.get(url, headers=read_headers)
        assert denied.status_code == 403
        assert allowed.status_code == 200

    for url, body in [
        (f"/api/v1/nodes/{NODE_ID}/power/pause", {}),
        (f"/api/v1/nodes/{NODE_ID}/rgb/set", {"color": [1, 2, 3]}),
        (f"/api/v1/nodes/{NODE_ID}/rgb/off", {}),
    ]:
        denied = client.post(url, json=body, headers=read_headers)
        allowed = client.post(url, json=body, headers=write_headers)
        assert denied.status_code == 403
        assert allowed.status_code == 200


def test_rgb_set_rejects_oversized_body_before_forwarding(fake_node, tmp_path):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)
    body = {"effect": "solid", "color": [1, 2, 3], "padding": "x" * 9000}

    response = client.post(
        f"/api/v1/nodes/{NODE_ID}/rgb/set",
        json=body,
    )

    assert response.status_code == 413
    assert response.json()["detail"] == "RGB request body exceeds 8192 bytes"
    assert fake_node.requests == []


def test_metrics_routes_require_matching_scopes(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_routes = [
        ("GET", "/api/v1/metrics"),
        ("GET", "/api/v1/metrics/source"),
        ("GET", "/api/v1/metrics/source/cpu/history"),
    ]
    for method, path in read_routes:
        kwargs = {"headers": {"Authorization": "Bearer read-token"}}
        if method == "POST":
            kwargs["json"] = {"queries": []}
        allowed = getattr(client, method.lower())(path, **kwargs)
        assert allowed.status_code != 403, (method, path, allowed.text)
        denied_kwargs = {"headers": {"Authorization": "Bearer write-token"}}
        if method == "POST":
            denied_kwargs["json"] = {"queries": []}
        denied = getattr(client, method.lower())(path, **denied_kwargs)
        assert denied.status_code == 403, (method, path, denied.text)
    query_body = {"queries": []}
    query_read = client.post(
        "/api/v1/metrics/query",
        json=query_body,
        headers={"Authorization": "Bearer read-token"},
    )
    assert query_read.status_code != 403
    query_write = client.post(
        "/api/v1/metrics/query",
        json=query_body,
        headers={"Authorization": "Bearer write-token"},
    )
    assert query_write.status_code == 403
    allowed_push = client.post(
        "/api/v1/metrics/source",
        json={"metrics": {"cpu": 1}},
        headers={"Authorization": "Bearer write-token"},
    )
    assert allowed_push.status_code != 403
    denied_push = client.post(
        "/api/v1/metrics/source",
        json={"metrics": {"cpu": 1}},
        headers={"Authorization": "Bearer read-token"},
    )
    assert denied_push.status_code == 403


@pytest.mark.parametrize("method,url,body,node_path", PROXY_CASES)
def test_proxy_omits_authorization_when_no_token_configured(
    fake_node, tmp_path, method, url, body, node_path
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path)
    client = _client(app)

    response = client.get(url) if method == "get" else client.post(url, json=body)

    assert response.status_code == 200, response.text
    record = fake_node.requests[-1]
    assert "authorization" not in record["headers"]


def test_per_node_registration_token_wins_over_global(fake_node, tmp_path):
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token="global-token",
        node_token="per-node-token",
    )

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/power/state")

    assert response.status_code == 200, response.text
    assert fake_node.requests[-1]["headers"]["authorization"] == "Bearer per-node-token"

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/pd/state")
    assert response.status_code == 200, response.text
    assert fake_node.requests[-1]["path"] == "/pd/state"
    assert fake_node.requests[-1]["headers"]["authorization"] == "Bearer per-node-token"


def test_pd_state_proxy_preserves_unconfigured_node_status(fake_node, tmp_path):
    state = {
        "available": False,
        "connected": False,
        "port": None,
        "role": "none",
        "data_role": None,
        "negotiated_voltage": None,
        "negotiated_current": None,
        "max_voltage": None,
        "max_current": None,
        "actual_voltage": None,
        "actual_current": None,
        "actual_power": None,
        "cable_5a": None,
        "device_type": "unknown",
        "telemetry_source": "linux_typec_sysfs",
        "error": "Type-C sysfs is not configured",
    }
    fake_node.responder = lambda _method, _record: (200, state, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/pd/state")

    assert response.status_code == 200
    assert response.json() == state
    assert fake_node.requests[-1]["path"] == "/pd/state"
    assert fake_node.requests[-1]["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_registration_accepts_token_without_serializing_it(fake_node, tmp_path):
    app, state = _build_app(
        fake_node.server_address[1], tmp_path, global_token="global-token"
    )
    client = _client(app)

    registered = client.post(
        "/api/v1/nodes/register",
        json={
            "id": NODE_ID,
            "host": "127.0.0.1",
            "api_port": str(fake_node.server_address[1]),
            "stream_port": str(fake_node.server_address[1]),
            "cap": "hid,video,audio,power",
            "api_token": "registered-node-token",
        },
    )

    assert registered.status_code == 200, registered.text
    assert "registered-node-token" not in registered.text
    assert "api_token" not in registered.json()["node"]
    assert state.nodes[NODE_ID].api_token == "registered-node-token"

    listed = client.get("/api/v1/nodes")
    assert listed.status_code == 200
    assert "registered-node-token" not in listed.text
    assert "api_token" not in listed.text

    proxied = client.get(f"/api/v1/nodes/{NODE_ID}/power/state")
    assert proxied.status_code == 200, proxied.text
    assert (
        fake_node.requests[-1]["headers"]["authorization"]
        == "Bearer registered-node-token"
    )


def test_webrtc_raw_proxy_passes_node_401_through(fake_node, tmp_path):
    fake_node.responder = lambda method, record: (
        401,
        {"error": "unauthorized"},
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/streams/{NODE_ID}/webrtc", json={"type": "offer", "sdp": "v=0"}
    )

    assert response.status_code == 401
    assert response.json() == {"error": "unauthorized"}
    assert TOKEN not in response.text


def test_webrtc_signaling_uses_scoped_gateway_without_node_token(
    fake_node, tmp_path
):
    calls = []

    async def gateway(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return b'{"type":"answer","sdp":"v=0"}'

    app, state = _build_app(
        fake_node.server_address[1], tmp_path,
        global_token=TOKEN, node_token="node-secret",
    )
    state.core_node_gateway_request = gateway

    response = _client(app).post(
        f"/api/v1/streams/{NODE_ID}/webrtc?console=Console_2",
        json={"type": "offer", "sdp": "v=0"},
    )

    assert response.status_code == 200
    assert response.headers["content-type"].startswith("application/json")
    assert response.json() == {"type": "answer", "sdp": "v=0"}
    assert calls == [
        (
            NODE_ID,
            "POST",
            "/webrtc/offer?console=Console_2",
            {
                "path_prefix": "/webrtc/offer",
                "purpose": "webrtc-signaling",
                "timeout": 10.0,
                "body": b'{"type": "offer", "sdp": "v=0"}',
                "headers": {"Content-Type": "application/json"},
            },
        )
    ]
    assert fake_node.requests == []


def test_codec_proxy_passes_node_401_through(fake_node, tmp_path):
    fake_node.responder = lambda method, record: (
        401,
        {"ok": False, "error": "unauthorized"},
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/streams/{NODE_ID}/codec")

    assert response.status_code == 401
    assert response.json() == {"ok": False, "error": "unauthorized"}
    assert TOKEN not in response.text


def test_remote_stream_codec_query_uses_core_gateway(fake_node, tmp_path):
    from types import SimpleNamespace

    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(
            status_code=200,
            content=b'{"codec":"h264","available":[]}',
            text='{"codec":"h264","available":[]}',
        )

    state = AppState()
    node = _node(fake_node.server_address[1], api_token="node-secret")
    state.nodes[NODE_ID] = node
    streams = StreamManager(state)
    streams._captures[NODE_ID] = _RemoteStream(
        NODE_ID, f"http://127.0.0.1:{fake_node.server_address[1]}/stream.m3u8"
    )
    state.core_node_http = node_http
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        streams=streams,
        node_api_token=TOKEN,
    )

    response = _client(app).get(f"/api/v1/streams/{NODE_ID}/codec")

    assert response.status_code == 200, response.text
    assert response.json() == {"codec": "h264", "available": []}
    assert calls == [
        (NODE_ID, "GET", "/codec", {"headers": None, "body": None, "timeout": 5.0})
    ]
    assert fake_node.requests == []


@pytest.mark.parametrize(
    "url",
    [
        f"/api/v1/nodes/{NODE_ID}/power/state",
        f"/api/v1/streams/{NODE_ID}/snapshot",
        f"/api/v1/nodes/{NODE_ID}/ui/hints",
    ],
)
def test_node_401_maps_to_clear_token_free_controller_error(fake_node, tmp_path, url):
    fake_node.responder = lambda method, record: (
        401,
        {"error": "unauthorized"},
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(url)

    assert response.status_code == 502
    detail = response.json()["detail"]
    assert "401" in detail
    assert "bearer token" in detail.lower()
    assert TOKEN not in response.text


def test_remote_clipboard_uses_rust_node_and_forwards_node_token(fake_node, tmp_path):
    node_clipboard = {"ok": True, "bytes": 14, "text": "from Rust node"}
    fake_node.responder = lambda _method, _record: (
        200,
        node_clipboard,
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/remote/{NODE_ID}/clipboard")

    assert response.status_code == 200, response.text
    assert response.json() == {"text": "from Rust node", "source": "node"}
    record = fake_node.requests[-1]
    assert record["method"] == "GET"
    assert record["path"] == "/clipboard"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"
    assert TOKEN not in response.text


def test_remote_clipboard_write_forwards_to_rust_node_with_write_scope(fake_node, tmp_path):
    fake_node.responder = lambda _method, _record: (
        200,
        {"ok": True, "written": True, "bytes": 12, "tool": "wl-copy"},
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/remote/{NODE_ID}/clipboard", json={"text": "from controller"}
    )

    assert response.status_code == 200, response.text
    assert response.json()["written"] is True
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/clipboard"
    assert record["body"] == {"text": "from controller"}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


@pytest.mark.parametrize(
    "body, status, message",
    [
        ({"text": "x", "extra": True}, 400, "only text"),
        ({"text": "bad\x00text"}, 400, "NUL"),
        ({"text": "x" * (64 * 1024 + 1)}, 413, "65536"),
    ],
)
def test_remote_clipboard_write_rejects_invalid_payload(fake_node, tmp_path, body, status, message):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(f"/api/v1/remote/{NODE_ID}/clipboard", json=body)

    assert response.status_code == status, response.text
    assert message.lower() in response.text.lower()
    assert not fake_node.requests


def test_remote_clipboard_write_rejects_duplicate_or_invalid_utf8_json(fake_node, tmp_path):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)

    duplicate = client.post(
        f"/api/v1/remote/{NODE_ID}/clipboard",
        content=b'{"text":"first","text":"second"}',
        headers={"Content-Type": "application/json"},
    )
    invalid_utf8 = client.post(
        f"/api/v1/remote/{NODE_ID}/clipboard",
        content=b'{"text":"\xff"}',
        headers={"Content-Type": "application/json"},
    )

    assert duplicate.status_code == 400
    assert "duplicate" in duplicate.text.lower()
    assert invalid_utf8.status_code == 400
    assert "valid json" in invalid_utf8.text.lower()
    assert not fake_node.requests


def test_remote_clipboard_default_prefers_legacy_agent(fake_node, tmp_path):
    app, state = _build_app(fake_node.server_address[1], tmp_path)

    class AgentSocket:
        _clipboard_future = None

        async def send_text(self, message):
            assert json.loads(message) == {"type": "clipboard_get"}
            self._clipboard_future.set_result("from legacy agent")

    state.agent_connections = {NODE_ID: AgentSocket()}

    response = _client(app).get(f"/api/v1/remote/{NODE_ID}/clipboard")

    assert response.status_code == 200, response.text
    assert response.json() == {"text": "from legacy agent", "source": "agent"}
    assert fake_node.requests == []


def test_remote_clipboard_source_ocr_bypasses_agent_and_node(
    fake_node, tmp_path, monkeypatch
):
    from io import BytesIO
    from types import SimpleNamespace

    from PIL import Image
    from screen_reader import ScreenReader

    image_bytes = BytesIO()
    Image.new("RGB", (24, 16), color=(20, 40, 60)).save(image_bytes, format="JPEG")

    async def fake_snapshot(_self, node_id):
        assert node_id == NODE_ID
        return image_bytes.getvalue()

    async def fake_read_screen(_self, image, *, use_ai, level):
        assert image.size == (24, 16)
        assert use_ai is False
        assert level == "auto"
        return SimpleNamespace(raw_text="forced OCR text")

    class AgentSocket:
        async def send_text(self, _message):
            pytest.fail("source=ocr must bypass the legacy agent")

    monkeypatch.setattr(StreamManager, "get_snapshot", fake_snapshot)
    monkeypatch.setattr(ScreenReader, "read_screen", fake_read_screen)
    app, state = _build_app(fake_node.server_address[1], tmp_path)
    state.agent_connections = {NODE_ID: AgentSocket()}

    response = _client(app).get(
        f"/api/v1/remote/{NODE_ID}/clipboard?source=ocr"
    )

    assert response.status_code == 200, response.text
    assert response.json() == {"text": "forced OCR text", "source": "ocr"}
    assert fake_node.requests == []


def test_remote_clipboard_rejects_unknown_source_without_fetching(
    fake_node, tmp_path, monkeypatch
):
    async def unexpected_snapshot(*_args, **_kwargs):
        pytest.fail("unknown source must be rejected before OCR")

    monkeypatch.setattr(StreamManager, "get_snapshot", unexpected_snapshot)
    app, state = _build_app(fake_node.server_address[1], tmp_path)

    class AgentSocket:
        async def send_text(self, _message):
            pytest.fail("unknown source must be rejected before agent access")

    state.agent_connections = {NODE_ID: AgentSocket()}
    response = _client(app).get(
        f"/api/v1/remote/{NODE_ID}/clipboard?source=unknown"
    )

    assert response.status_code == 400
    assert fake_node.requests == []


def test_remote_clipboard_malformed_node_response_falls_back_to_ocr(
    fake_node, tmp_path, monkeypatch
):
    from io import BytesIO

    from PIL import Image
    from screen_reader import ScreenReader, TextRegion

    encoded = BytesIO()
    Image.new("RGB", (24, 16), color=(20, 40, 60)).save(encoded, format="JPEG")
    jpeg_frame = encoded.getvalue()
    fake_node.responder = lambda _method, _record: (
        200,
        {"ok": True, "text": ["not", "text"]},
        "application/json",
    )

    async def fake_snapshot(_self, node_id):
        assert node_id == NODE_ID
        return jpeg_frame

    async def fake_advanced_ocr(_self, image, _arr, _screen_type):
        assert isinstance(image, Image.Image)
        assert image.mode == "RGB"
        assert image.size == (24, 16)
        return [TextRegion("screen text", 1, 1, 20, 10, confidence=0.99)]

    monkeypatch.setattr(StreamManager, "get_snapshot", fake_snapshot)
    # Exercise the real supported read_screen entry point and only stub the
    # expensive OCR engine, making the fallback deterministic in unit tests.
    monkeypatch.setattr(ScreenReader, "_check_tesseract", lambda _self: True)
    monkeypatch.setattr(
        ScreenReader, "_detect_screen_type", lambda _self, _arr: "gui_light"
    )
    monkeypatch.setattr(ScreenReader, "_advanced_ocr", fake_advanced_ocr)
    monkeypatch.setattr(ScreenReader, "_detect_elements", lambda *_args: [])
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/remote/{NODE_ID}/clipboard")

    assert response.status_code == 200, response.text
    assert response.json() == {"text": "screen text", "source": "ocr"}
    assert fake_node.requests[-1]["path"] == "/clipboard"


def test_remote_clipboard_ocr_fallback_rejects_oversized_frame(
    fake_node, tmp_path, monkeypatch
):
    fake_node.responder = lambda _method, _record: (
        200,
        {"ok": True, "text": ["not", "text"]},
        "application/json",
    )

    async def oversized_snapshot(_self, node_id):
        assert node_id == NODE_ID
        return b"x" * (8 * 1024 * 1024 + 1)

    from screen_reader import ScreenReader

    async def unexpected_read_screen(*_args, **_kwargs):
        pytest.fail("oversized frame must not be sent to OCR")

    monkeypatch.setattr(StreamManager, "get_snapshot", oversized_snapshot)
    monkeypatch.setattr(ScreenReader, "read_screen", unexpected_read_screen)
    app, _ = _build_app(fake_node.server_address[1], tmp_path)

    response = _client(app).get(f"/api/v1/remote/{NODE_ID}/clipboard")

    assert response.status_code == 200, response.text
    assert response.json() == {"text": "", "source": "none"}


def test_remote_clipboard_ocr_fallback_rejects_invalid_image_bytes(
    fake_node, tmp_path, monkeypatch
):
    fake_node.responder = lambda _method, _record: (
        200,
        {"ok": True, "text": ["not", "text"]},
        "application/json",
    )

    async def invalid_snapshot(_self, node_id):
        assert node_id == NODE_ID
        return b"not a JPEG frame"

    from screen_reader import ScreenReader

    async def unexpected_read_screen(*_args, **_kwargs):
        pytest.fail("invalid image bytes must not be sent to OCR")

    monkeypatch.setattr(StreamManager, "get_snapshot", invalid_snapshot)
    monkeypatch.setattr(ScreenReader, "read_screen", unexpected_read_screen)
    app, _ = _build_app(fake_node.server_address[1], tmp_path)

    response = _client(app).get(f"/api/v1/remote/{NODE_ID}/clipboard")

    assert response.status_code == 200, response.text
    assert response.json() == {"text": "", "source": "none"}


def test_remote_clipboard_ocr_fallback_rejects_oversized_image_dimensions(
    fake_node, tmp_path, monkeypatch
):
    from PIL import Image
    from screen_reader import ScreenReader

    fake_node.responder = lambda _method, _record: (
        200,
        {"ok": True, "text": ["not", "text"]},
        "application/json",
    )

    async def snapshot(_self, node_id):
        assert node_id == NODE_ID
        return b"jpeg-header"

    class OversizedJpegHeader:
        format = "JPEG"
        size = (5000, 4000)

        def load(self):
            pytest.fail("oversized image must be rejected before decoding")

    monkeypatch.setattr(StreamManager, "get_snapshot", snapshot)
    monkeypatch.setattr(Image, "open", lambda _stream: OversizedJpegHeader())

    async def unexpected_read_screen(*_args, **_kwargs):
        pytest.fail("oversized image must not be sent to OCR")

    monkeypatch.setattr(ScreenReader, "read_screen", unexpected_read_screen)
    app, _ = _build_app(fake_node.server_address[1], tmp_path)

    response = _client(app).get(f"/api/v1/remote/{NODE_ID}/clipboard")

    assert response.status_code == 200, response.text
    assert response.json() == {"text": "", "source": "none"}


def test_remote_clipboard_unavailable_node_and_no_frame_return_none(
    fake_node, tmp_path, monkeypatch
):
    fake_node.responder = lambda _method, _record: (
        503,
        {
            "ok": False,
            "code": "desktop.no_display",
            "error": "no display clipboard is available",
        },
        "application/json",
    )

    async def no_snapshot(_self, node_id):
        assert node_id == NODE_ID
        return None

    monkeypatch.setattr(StreamManager, "get_snapshot", no_snapshot)
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/remote/{NODE_ID}/clipboard")

    assert response.status_code == 200, response.text
    assert response.json() == {"text": "", "source": "none"}
    assert fake_node.requests[-1]["path"] == "/clipboard"


def test_json_input_proxy_maps_node_401_to_clear_error(fake_node, tmp_path):
    fake_node.responder = lambda method, record: (
        401,
        {"error": "unauthorized"},
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/proxy/input/key", json={"key": "a"}
    )

    assert response.status_code == 502
    assert "401" in response.json()["detail"]
    assert TOKEN not in response.text


def test_json_input_proxy_uses_core_gateway_without_forwarding_node_token(
    fake_node, tmp_path
):
    from types import SimpleNamespace

    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return SimpleNamespace(status_code=200, content=b'{"ok":true}')

    app, state = _build_app(
        fake_node.server_address[1], tmp_path, global_token=TOKEN, node_token="node-secret"
    )
    state.core_node_http = node_http

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/proxy/input/key", json={"key": "a"}
    )

    assert response.status_code == 200
    assert response.json() == {"ok": True}
    assert calls == [
        (
            NODE_ID,
            "POST",
            "/input/key",
            {
                "headers": {"Content-Type": "application/json"},
                "body": b'{"key": "a"}',
                "timeout": 5.0,
            },
        )
    ]
    assert "node-secret" not in response.text


def test_remote_clipboard_write_requires_write_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    app, _ = _build_app(
        fake_node.server_address[1], tmp_path, global_token=TOKEN,
        auth_enabled=True, mesh_ca=mesh_ca,
    )
    client = _client(app)
    read = client.post(
        f"/api/v1/remote/{NODE_ID}/clipboard",
        json={"text": "denied"}, headers={"Authorization": "Bearer read-token"},
    )
    write = client.post(
        f"/api/v1/remote/{NODE_ID}/clipboard",
        json={"text": "allowed"}, headers={"Authorization": "Bearer write-token"},
    )
    assert read.status_code == 403
    assert write.status_code != 403


def test_stream_routes_require_matching_scopes(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}

    for url in (
        "/api/v1/streams",
        f"/api/v1/streams/{NODE_ID}/snapshot",
    ):
        denied = client.get(url, headers=write_headers)
        assert denied.status_code == 403, (url, denied.text)
        allowed = client.get(url, headers=read_headers)
        assert allowed.status_code != 403, (url, allowed.text)


def test_stream_router_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        0,
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}

    denied = client.get("/api/v1/routes", headers=write_headers)
    assert denied.status_code == 403, denied.text
    allowed = client.get("/api/v1/routes", headers=read_headers)
    assert allowed.status_code != 403, allowed.text

    for url, method in (
        ("/api/v1/routes", "post"),
        ("/api/v1/routes/route-1", "delete"),
        ("/api/v1/routes/route-1/start", "post"),
        ("/api/v1/routes/route-1/stop", "post"),
    ):
        denied = getattr(client, method)(url, headers=read_headers)
        assert denied.status_code == 403, (method, url, denied.text)
        allowed = getattr(client, method)(url, headers=write_headers)
        assert allowed.status_code != 403, (method, url, allowed.text)

    offer = {"type": "offer", "sdp": "v=0"}
    denied = client.post(
        f"/api/v1/streams/{NODE_ID}/webrtc", json=offer, headers=read_headers
    )
    assert denied.status_code == 403, denied.text
    allowed = client.post(
        f"/api/v1/streams/{NODE_ID}/webrtc", json=offer, headers=write_headers
    )
    assert allowed.status_code != 403, allowed.text


def test_token_never_appears_in_responses_or_logs(fake_node, tmp_path, caplog):
    caplog.set_level(logging.DEBUG)
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)

    responses = [
        client.get(f"/api/v1/streams/{NODE_ID}/snapshot"),
        client.get(f"/api/v1/nodes/{NODE_ID}/ui/hints"),
        client.get(f"/api/v1/nodes/{NODE_ID}/power/state"),
        client.post(
            f"/api/v1/streams/{NODE_ID}/webrtc", json={"type": "offer", "sdp": "v=0"}
        ),
    ]

    for response in responses:
        assert TOKEN not in response.text
    assert TOKEN not in caplog.text


async def test_metrics_poller_sends_global_token(fake_node):
    state = AppState()
    state.node_api_token = TOKEN
    node = _node(fake_node.server_address[1])
    collector = MetricsCollector(state)
    source = MetricSource(id=NODE_ID, name="fake")

    assert await collector._fetch_agent(node, source) is True
    assert fake_node.requests[-1]["path"] == "/agent/metrics"
    assert fake_node.requests[-1]["headers"]["authorization"] == f"Bearer {TOKEN}"


async def test_metrics_poller_omits_header_without_token(fake_node):
    state = AppState()
    node = _node(fake_node.server_address[1])
    collector = MetricsCollector(state)
    source = MetricSource(id=NODE_ID, name="fake")

    assert await collector._fetch_agent(node, source) is True
    assert "authorization" not in fake_node.requests[-1]["headers"]


async def test_metrics_poller_uses_core_node_gateway_in_capability_mode():
    state = AppState()
    calls = []

    class Response:
        status_code = 200
        content = b'{"cpu_temp": 42.5}'

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return Response()

    state.core_node_http = node_http
    node = _node(_unused_port())
    collector = MetricsCollector(state)
    source = MetricSource(id=NODE_ID, name="fake")

    assert await collector._fetch_agent(node, source) is True
    assert calls == [(NODE_ID, "GET", "/agent/metrics", {"timeout": 2.0})]
    assert source.metrics["cpu_temp"] == 42.5


def test_node_api_proxy_uses_core_gateway_without_forwarding_token(fake_node, tmp_path):
    app, state = _build_app(
        fake_node.server_address[1], tmp_path, global_token=TOKEN, node_token=TOKEN
    )
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return type("Response", (), {
            "status_code": 200,
            "content": b'{"power":"on"}',
            "text": '{"power":"on"}',
        })()

    state.core_node_http = node_http
    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/power/state")

    assert response.status_code == 200
    assert response.json() == {"power": "on"}
    assert calls == [(NODE_ID, "GET", "/power/state", {
        "headers": None, "body": None, "timeout": 5.0,
    })]


def test_audio_api_proxy_uses_core_gateway(fake_node, tmp_path):
    app, state = _build_app(
        fake_node.server_address[1], tmp_path, global_token=TOKEN, node_token=TOKEN
    )
    calls = []

    async def node_http(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return type("Response", (), {
            "status_code": 200,
            "content": b'{"nodes":{},"links":[]}',
            "text": '{"nodes":{},"links":[]}',
        })()

    state.core_node_http = node_http
    response = _client(app).get(f"/api/v1/audio/nodes?node_id={NODE_ID}")

    assert response.status_code == 200
    assert response.json() == {"nodes": {}, "links": []}
    assert calls == [(NODE_ID, "GET", "/audio/nodes", {
        "port": "api",
        "headers": {"Content-Type": "application/json"},
        "body": None,
        "timeout": 30.0,
    })]


def test_large_audio_artwork_proxy_uses_scoped_gateway(fake_node, tmp_path):
    app, state = _build_app(
        fake_node.server_address[1], tmp_path, global_token=TOKEN, node_token=TOKEN
    )
    calls = []

    async def gateway_request(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return b'{"ok":true}'

    state.core_node_gateway_request = gateway_request

    async def node_http(*_args, **_kwargs):
        pytest.fail("large artwork must use the scoped gateway")

    state.core_node_http = node_http
    artwork = "x" * (40 * 1024)
    response = _client(app).post(
        "/api/v1/audio/media/artwork",
        json={"node_id": NODE_ID, "artwork": artwork},
    )

    assert response.status_code == 200
    assert response.json() == {"ok": True}
    assert len(calls) == 1
    node_id, method, path, kwargs = calls[0]
    assert (node_id, method, path) == (NODE_ID, "POST", "/audio/media/artwork")
    assert kwargs["path_prefix"] == "/audio/media/artwork"
    assert kwargs["purpose"] == "audio-proxy"
    assert kwargs["headers"] == {"Content-Type": "application/json"}
    assert json.loads(kwargs["body"]) == {"artwork": artwork}


def test_config_reads_node_api_token_from_env(monkeypatch):
    monkeypatch.setenv("OZMA_NODE_API_TOKEN", TOKEN)
    assert Config.from_env().node_api_token == TOKEN


def test_node_info_to_dict_excludes_api_token():
    node = _node(_unused_port(), api_token=TOKEN)
    assert "api_token" not in node.to_dict()
    assert TOKEN not in json.dumps(node.to_dict())


def _unused_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def test_node_display_includes_per_console_hls_status(fake_node, tmp_path):
    fake_node.responder = lambda method, record: (
        200,
        {
            "ok": True,
            "display_outputs": [
                {"index": 0, "name": "Console_0", "source_type": "dbus"},
                {"index": 1, "name": "Console_1", "source_type": "dbus"},
            ],
            "display_capture": {"active_console": 0, "provider": "dbus"},
            "multi_console_hls": {
                "enabled": True,
                "max_pipelines": 2,
                "active_console": 0,
                "consoles": [
                    {"console": 0, "active": True, "status": "running"},
                    {"console": 1, "active": False, "status": "running"},
                ],
            },
        },
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/display")

    assert response.status_code == 200, response.text
    body = response.json()
    assert body["multi_console_hls"]["enabled"] is True
    assert body["multi_console_hls"]["consoles"][1]["console"] == 1


def test_node_wallpaper_proxy_forwards_status_and_local_path(fake_node, tmp_path):
    status_document = {
        "ok": True,
        "available": True,
        "tool": "feh",
        "last_applied": None,
        "verified": False,
    }
    change_document = {
        "ok": True,
        "applied": True,
        "path": "/srv/wallpapers/guest.png",
        "tool": "feh",
        "format": "png",
        "bytes": 128,
        "argv": ["feh", "--bg-fill", "/srv/wallpapers/guest.png"],
    }

    def responder(method, record):
        if method == "GET":
            return 200, status_document, "application/json"
        return 200, change_document, "application/json"

    fake_node.responder = responder
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)

    status = client.get(f"/api/v1/nodes/{NODE_ID}/wallpaper")
    change = client.post(
        f"/api/v1/nodes/{NODE_ID}/wallpaper",
        json={"path": "/srv/wallpapers/guest.png"},
    )

    assert status.status_code == 200, status.text
    assert status.json() == status_document
    assert change.status_code == 200, change.text
    assert change.json() == change_document
    assert [request["path"] for request in fake_node.requests] == [
        "/wallpaper",
        "/wallpaper",
    ]
    assert fake_node.requests[0]["headers"]["authorization"] == f"Bearer {TOKEN}"
    assert fake_node.requests[1]["headers"]["authorization"] == f"Bearer {TOKEN}"
    assert fake_node.requests[1]["body"] == {"path": "/srv/wallpapers/guest.png"}


def test_node_wallpaper_proxy_preserves_typed_node_error(fake_node, tmp_path):
    expected = {
        "ok": False,
        "code": "wallpaper.remote_unsupported",
        "error": "Wallpaper paths must be local files.",
        "remediation": "Use a file that already exists on the target node.",
    }
    fake_node.responder = lambda _method, _record: (400, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/wallpaper", json={"path": "https://example.test/a.png"}
    )

    assert response.status_code == 400, response.text
    assert response.json() == expected
    assert TOKEN not in response.text


def test_node_wallpaper_proxy_requires_read_and_write_scopes(
    fake_node, tmp_path, monkeypatch
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["read", "write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    base = f"/api/v1/nodes/{NODE_ID}/wallpaper"

    read = client.get(base, headers={"Authorization": "Bearer read-token"})
    denied_write = client.post(
        base,
        json={"path": "/tmp/image.png"},
        headers={"Authorization": "Bearer read-token"},
    )
    allowed_write = client.post(
        base,
        json={"path": "/tmp/image.png"},
        headers={"Authorization": "Bearer write-token"},
    )

    assert read.status_code == 200, read.text
    assert denied_write.status_code == 403, denied_write.text
    assert allowed_write.status_code == 200, allowed_write.text
    assert [request["method"] for request in fake_node.requests] == ["GET", "POST"]


@pytest.mark.parametrize(
    "payload,expected_status",
    [
        (b"{", 400),
        (b"[]", 400),
        (b'{"path":"/tmp/a.png","extra":true}', 400),
        (json.dumps({"path": "/" + "a" * 4096}).encode(), 400),
        (b'{"path":"/tmp/a.png"}' + b" " * (8 * 1024), 413),
    ],
)
def test_node_wallpaper_proxy_rejects_invalid_request_body(
    fake_node, tmp_path, payload, expected_status
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/wallpaper",
        content=payload,
        headers={"content-type": "application/json"},
    )

    assert response.status_code == expected_status, response.text
    assert fake_node.requests == []


def test_node_api_proxy_brackets_registered_ipv6_authority(
    fake_node, tmp_path, monkeypatch
):
    import urllib.request

    app, state = _build_app(
        fake_node.server_address[1], tmp_path, global_token=TOKEN
    )
    state.nodes[NODE_ID].host = "2001:db8::7"
    seen = {}

    class FakeResponse:
        status = 200

        def __enter__(self):
            return self

        def __exit__(self, *_args):
            return None

        def read(self):
            return json.dumps(
                {"display_outputs": [], "display_capture": {}}
            ).encode()

    def fake_urlopen(request, timeout):
        seen["url"] = request.full_url
        seen["authorization"] = request.get_header("Authorization")
        seen["timeout"] = timeout
        return FakeResponse()

    monkeypatch.setattr(urllib.request, "urlopen", fake_urlopen)
    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/display")

    assert response.status_code == 200, response.text
    assert seen["url"] == (
        f"http://[2001:db8::7]:{fake_node.server_address[1]}"
        "/api/v1/connection"
    )
    assert seen["authorization"] == f"Bearer {TOKEN}"


@pytest.mark.parametrize(
    "host",
    [
        "fe80::1%eth0",
        "https://node.example",
        "[2001:db8::7]:7380",
        "999.1.2.3",
    ],
)
def test_node_api_proxy_rejects_invalid_registered_authority(
    fake_node, tmp_path, monkeypatch, host
):
    import urllib.request

    app, state = _build_app(fake_node.server_address[1], tmp_path)
    state.nodes[NODE_ID].host = host

    def unexpected_urlopen(*_args, **_kwargs):
        pytest.fail("invalid registered authority must not trigger a request")

    monkeypatch.setattr(urllib.request, "urlopen", unexpected_urlopen)
    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/display")

    assert response.status_code == 503
    assert "invalid HTTP API host" in response.json()["detail"]


@pytest.mark.parametrize("api_port", [0, 65536, -1, "nonnumeric", True])
def test_node_api_proxy_rejects_invalid_registered_api_port(
    fake_node, tmp_path, monkeypatch, api_port
):
    import urllib.request

    app, state = _build_app(fake_node.server_address[1], tmp_path)
    state.nodes[NODE_ID].api_port = api_port

    def unexpected_urlopen(*_args, **_kwargs):
        pytest.fail("invalid registered API port must not trigger a request")

    monkeypatch.setattr(urllib.request, "urlopen", unexpected_urlopen)
    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/display")

    assert response.status_code == 503
    assert "valid HTTP API port" in response.json()["detail"]


def test_capability_stream_discovery_only_advertises_gateway_proxy(
    fake_node, tmp_path
):
    app, state = _build_app(
        fake_node.server_port, tmp_path, global_token=TOKEN, node_token="per-node-secret"
    )
    calls = []

    async def node_http(*_args, **_kwargs):
        pytest.fail("stream discovery must not fetch node HTTP")

    async def gateway_request(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return b"#EXTM3U\nseg_00000.ts\n"

    state.core_node_http = node_http
    state.core_node_gateway_request = gateway_request
    client = _client(app)
    url = f"/api/v1/streams/{NODE_ID}/hls/stream.m3u8"

    listing = client.get("/api/v1/streams")
    single = client.get(f"/api/v1/streams/{NODE_ID}")
    nodes = client.get("/api/v1/nodes")
    detail = client.get(f"/api/v1/nodes/{NODE_ID}")
    for response in (listing, single, nodes, detail):
        assert response.status_code == 200, response.text
        assert "http://127.0.0.1" not in response.text
        assert TOKEN not in response.text
        assert "per-node-secret" not in response.text
    assert listing.json()["streams"][0]["url"] == url
    assert single.json()["url"] == url
    assert nodes.json()["nodes"][0]["stream_url"] == url
    assert detail.json()["stream_url"] == url
    assert fake_node.requests == []
    assert calls == []

    proxied = client.get(url)
    assert proxied.status_code == 200, proxied.text
    assert proxied.content == b"#EXTM3U\nseg_00000.ts\n"
    assert calls[0][:3] == (NODE_ID, "GET", "/stream/stream.m3u8")
    assert calls[0][3]["path_prefix"] == "/stream"
    assert fake_node.requests == []


def test_capability_hls_proxy_requires_node_use_before_gateway(
    fake_node, tmp_path, monkeypatch
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    monkeypatch.setattr(controller_api, "verify_jwt", lambda _token, _key: {"sub": "reader", "scopes": ["read"]})
    app, state = _build_app(
        fake_node.server_port, tmp_path, global_token=TOKEN,
        auth_enabled=True, mesh_ca=mesh_ca,
    )
    node = state.nodes[NODE_ID]
    node.owner_id = "other-user"
    calls = []

    async def gateway_request(node_id, method, path, **kwargs):
        calls.append((node_id, method, path, kwargs))
        return b"#EXTM3U\n"

    state.core_node_http = gateway_request
    state.core_node_gateway_request = gateway_request
    client = _client(app)
    headers = {"Authorization": "Bearer reader-token"}
    url = f"/api/v1/streams/{NODE_ID}/hls/stream.m3u8"

    denied = client.get(url, headers=headers)
    assert denied.status_code == 403, denied.text
    assert calls == []
    assert fake_node.requests == []

    node.share_permissions["reader"] = "use"
    allowed = client.get(url, headers=headers)
    assert allowed.status_code == 200, allowed.text
    assert len(calls) == 1
    assert calls[0][:3] == (NODE_ID, "GET", "/stream/stream.m3u8")
    assert fake_node.requests == []

@pytest.mark.parametrize("stream_path,api_port_matches,gateway_attached", [
    ("/private/live.m3u8", True, True),
    ("/stream/stream.m3u8", False, True),
    ("/stream/stream.m3u8", True, False),
])
def test_capability_stream_discovery_omits_unproxyable_node_urls(
    fake_node, tmp_path, stream_path, api_port_matches, gateway_attached
):
    app, state = _build_app(fake_node.server_port, tmp_path)
    node = state.nodes[NODE_ID]
    node.stream_path = stream_path
    if not api_port_matches:
        node.api_port = fake_node.server_port + 1
    # Capture was registered before the fields changed; a stale cached
    # direct URL must not be returned even when metadata later changes.
    async def node_http(*_args, **_kwargs):
        pytest.fail("stream discovery must not fetch node HTTP")

    async def gateway_request(*_args, **_kwargs):
        pytest.fail("unproxyable stream must not open a gateway handle")

    state.core_node_http = node_http
    if gateway_attached:
        state.core_node_gateway_request = gateway_request
    else:
        state.core_node_gateway_request = None
    client = _client(app)

    listing = client.get("/api/v1/streams")
    single = client.get(f"/api/v1/streams/{NODE_ID}")
    nodes = client.get("/api/v1/nodes")
    detail = client.get(f"/api/v1/nodes/{NODE_ID}")
    assert listing.status_code == 200, listing.text
    assert listing.json()["streams"] == []
    assert single.status_code == 404
    assert nodes.status_code == 200, nodes.text
    assert detail.status_code == 200, detail.text
    expected_proxy = (
        f"/api/v1/streams/{NODE_ID}/hls/stream.m3u8"
        if stream_path == "/stream/stream.m3u8" and api_port_matches
        else None
    )
    if expected_proxy is None:
        assert "stream_url" not in nodes.json()["nodes"][0]
        assert "stream_url" not in detail.json()
    else:
        # Core node list/detail use the pure node-field predicate from the Rust
        # core, independent of the legacy StreamManager capture cache/gateway.
        assert nodes.json()["nodes"][0]["stream_url"] == expected_proxy
        assert detail.json()["stream_url"] == expected_proxy
    for body in (nodes.json(), detail.json()):
        assert "http://127.0.0.1" not in json.dumps(body)
    if not gateway_attached:
        unavailable = client.get(f"/api/v1/streams/{NODE_ID}/hls/stream.m3u8")
        assert unavailable.status_code == 503, unavailable.text
    assert fake_node.requests == []


def test_direct_python_stream_discovery_retains_advertised_node_url(fake_node, tmp_path):
    app, _ = _build_app(fake_node.server_port, tmp_path, global_token=TOKEN)
    client = _client(app)
    expected = f"http://127.0.0.1:{fake_node.server_port}/stream/stream.m3u8"

    listing = client.get("/api/v1/streams")
    single = client.get(f"/api/v1/streams/{NODE_ID}")
    nodes = client.get("/api/v1/nodes")
    detail = client.get(f"/api/v1/nodes/{NODE_ID}")
    assert listing.json()["streams"][0]["url"] == expected
    assert single.json()["url"] == expected
    assert nodes.json()["nodes"][0]["stream_url"] == expected
    assert detail.json()["stream_url"] == expected


def test_capability_node_stream_proxy_encodes_id_like_rust_core(fake_node, tmp_path):
    from urllib.parse import quote

    app, state = _build_app(fake_node.server_port, tmp_path)
    node = state.nodes.pop(NODE_ID)
    special_id = "vm 1+ü._-~"
    node.id = special_id
    state.nodes[special_id] = node
    state.core_node_http = lambda *_args, **_kwargs: pytest.fail("must not fetch node HTTP")
    client = _client(app)
    expected = f"/api/v1/streams/{quote(special_id, safe='')}/hls/stream.m3u8"
    assert quote(special_id, safe="") == "vm%201%2B%C3%BC._-~"

    nodes = client.get("/api/v1/nodes")
    detail = client.get(f"/api/v1/nodes/{quote(special_id, safe='')}")
    assert nodes.status_code == 200, nodes.text
    assert detail.status_code == 200, detail.text
    assert nodes.json()["nodes"][0]["stream_url"] == expected
    assert detail.json()["stream_url"] == expected
    assert "http://127.0.0.1" not in json.dumps(nodes.json())
    assert "http://127.0.0.1" not in json.dumps(detail.json())


@pytest.mark.parametrize("stream_port,api_port", [(1, 1), (65535, 65535)])
def test_capability_node_stream_proxy_accepts_valid_port_bounds(
    fake_node, tmp_path, stream_port, api_port
):
    app, state = _build_app(fake_node.server_port, tmp_path)
    node = state.nodes[NODE_ID]
    node.stream_port = stream_port
    node.api_port = api_port
    state.core_node_http = lambda *_args, **_kwargs: pytest.fail("must not fetch node HTTP")
    client = _client(app)
    expected = f"/api/v1/streams/{NODE_ID}/hls/stream.m3u8"
    assert client.get("/api/v1/nodes").json()["nodes"][0]["stream_url"] == expected
    assert client.get(f"/api/v1/nodes/{NODE_ID}").json()["stream_url"] == expected


@pytest.mark.parametrize(
    "mutate",
    [
        lambda n: setattr(n, "stream_path", "/private/live.m3u8"),
        lambda n: setattr(n, "stream_path", "/stream/stream.m3u8/"),
        lambda n: setattr(n, "stream_path", "/stream/stream.m3u8?x=1"),
        lambda n: setattr(n, "stream_path", None),
        lambda n: setattr(n, "stream_port", 0),
        lambda n: setattr(n, "stream_port", 65536),
        lambda n: setattr(n, "stream_port", -1),
        lambda n: (setattr(n, "stream_port", True), setattr(n, "api_port", True)),
        lambda n: (setattr(n, "stream_port", 1), setattr(n, "api_port", True)),
        lambda n: (setattr(n, "stream_port", "1234"), setattr(n, "api_port", "1234")),
        lambda n: (
            setattr(n, "stream_port", float(n.stream_port)),
            setattr(n, "api_port", float(n.stream_port)),
        ),
        lambda n: setattr(n, "api_port", n.api_port + 1),
        lambda n: setattr(n, "api_port", str(n.stream_port)),
        lambda n: setattr(n, "api_port", None),
    ],
)
def test_capability_node_stream_proxy_refuses_non_rust_predicate_metadata(
    fake_node, tmp_path, mutate
):
    app, state = _build_app(fake_node.server_port, tmp_path)
    node = state.nodes[NODE_ID]
    mutate(node)
    state.core_node_http = lambda *_args, **_kwargs: pytest.fail("must not fetch node HTTP")
    client = _client(app)

    nodes = client.get("/api/v1/nodes")
    detail = client.get(f"/api/v1/nodes/{NODE_ID}")
    assert nodes.status_code == 200, nodes.text
    assert detail.status_code == 200, detail.text
    assert "stream_url" not in nodes.json()["nodes"][0]
    assert "stream_url" not in detail.json()
    for body in (nodes.json(), detail.json()):
        assert "http://127.0.0.1" not in json.dumps(body)


def test_legacy_direct_node_stream_url_is_not_changed_by_gateway_predicate(
    fake_node, tmp_path
):
    app, state = _build_app(fake_node.server_port, tmp_path)
    node = state.nodes[NODE_ID]
    node.stream_path = "/private/live.m3u8"
    node.api_port = node.api_port + 1
    client = _client(app)
    expected = f"http://127.0.0.1:{fake_node.server_port}/private/live.m3u8"
    assert client.get("/api/v1/nodes").json()["nodes"][0]["stream_url"] == expected
    assert client.get(f"/api/v1/nodes/{NODE_ID}").json()["stream_url"] == expected


def test_hls_proxy_forwards_a_per_console_playlist_path(fake_node, tmp_path):
    playlist = b"#EXTM3U\nseg_00000.ts\n"

    def responder(method, record):
        if record["path"] == "/stream/console-1/stream.m3u8":
            return 200, playlist, "application/vnd.apple.mpegurl"
        return 404, {"error": "missing"}, "application/json"

    fake_node.responder = responder
    app, _ = _build_app(fake_node.server_address[1], tmp_path)
    client = _client(app)

    response = client.get(
        f"/api/v1/streams/{NODE_ID}/hls/console-1/stream.m3u8"
    )

    assert response.status_code == 200, response.text
    assert response.content == playlist
    assert response.headers["content-type"].startswith("application/vnd.apple.mpegurl")
    assert fake_node.requests[-1]["path"] == "/stream/console-1/stream.m3u8"


def test_hls_proxy_uses_registered_host_and_node_authorization(
    fake_node, tmp_path, monkeypatch
):
    import aiohttp

    requests = []
    playlist = b"#EXTM3U\nseg_00000.ts\n"

    class FakeResponse:
        status = 200

        async def __aenter__(self):
            return self

        async def __aexit__(self, *args):
            return None

        async def read(self):
            return playlist

    class FakeSession:
        async def __aenter__(self):
            return self

        async def __aexit__(self, *args):
            return None

        def get(self, url, **kwargs):
            requests.append((url, kwargs))
            return FakeResponse()

    monkeypatch.setattr(aiohttp, "ClientSession", FakeSession)
    state = AppState()
    node = _node(fake_node.server_address[1], host="node.example", api_token=TOKEN)
    state.nodes[NODE_ID] = node
    streams = StreamManager(state, static_dir=tmp_path / "streams")
    streams.register_node(node)
    app = build_app(state, ScenarioManager(tmp_path / "scenarios.json", state),
                    streams=streams, node_api_token="")

    response = _client(app).get(f"/api/v1/streams/{NODE_ID}/hls/stream.m3u8")

    assert response.status_code == 200, response.text
    assert len(requests) == 1
    upstream_url, upstream_kwargs = requests[0]
    assert upstream_url == (
        f"http://node.example:{fake_node.server_address[1]}/stream/stream.m3u8"
    )
    assert upstream_kwargs["headers"] == {"Authorization": f"Bearer {TOKEN}"}
    assert response.content == playlist
    assert response.headers["content-type"].startswith("application/vnd.apple.mpegurl")


@pytest.mark.parametrize("filename", [
    "../stream.m3u8", "console-1/../../etc/passwd", "%2e%2e/secret",
    "stream.php", "seg_00001.m4s",
])
def test_hls_proxy_rejects_traversal(fake_node, tmp_path, filename):
    app, _ = _build_app(fake_node.server_address[1], tmp_path)

    response = _client(app).get(
        f"/api/v1/streams/{NODE_ID}/hls/{filename}", follow_redirects=False
    )

    assert response.status_code == 404
    assert fake_node.requests == []


def test_software_inventory_ingest_is_exempt_from_controller_auth(fake_node, tmp_path):
    """Node telemetry stays pushable when controller auth is enabled.

    Only the ingest POST is exempt; the fleet read views remain guarded.
    """
    app, _ = _build_app(
        fake_node.server_address[1], tmp_path, auth_enabled=True
    )
    client = _client(app)

    ingest = client.post(
        "/api/v1/software/hosts/node-1._ozma._udp.local./inventory",
        json={"records": [], "reported_at": 1.0},
    )
    assert ingest.status_code == 200, ingest.text

    read = client.get("/api/v1/software/hosts")
    assert read.status_code == 401


def test_backup_status_proxy_preserves_real_json_without_token_leak(fake_node, tmp_path):
    expected = {
        "ok": True,
        "supported": True,
        "configured": True,
        "restic": {"available": True, "program": "/usr/bin/restic"},
        "repo": {"path": "/srv/ozma-backup", "state": "ready"},
        "password": {"configured": True},
        "sources": ["/srv/data"],
        "restore_roots": ["/srv/restore"],
        "last_snapshot": {"id": "a" * 64, "short_id": "a" * 8},
        "snapshot_error": None,
        "last_run": None,
    }
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/backup/nodes/{NODE_ID}/status")

    assert response.status_code == 200, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["path"] == "/backup/status"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_backup_proxy_preserves_typed_errors_without_token_leak(fake_node, tmp_path):
    expected = {
        "ok": False,
        "supported": True,
        "code": "backup.path-not-allowed",
        "error": "the path is outside the configured backup allow-list",
        "remediation": "Only paths below --backup-source roots are allowed.",
    }
    fake_node.responder = lambda _method, _record: (400, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/backup/nodes/{NODE_ID}/run",
        json={"mode": "smart", "paths": ["/etc"], "tags": ["manual"]},
    )

    assert response.status_code == 400, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["path"] == "/backup/run"
    assert record["body"] == {
        "mode": "smart",
        "paths": ["/etc"],
        "tags": ["manual"],
    }
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_backup_snapshots_proxy_preserves_node_document(fake_node, tmp_path):
    expected = {
        "ok": True,
        "snapshots": [{"id": "b" * 64, "short_id": "b" * 8, "tags": ["manual"]}],
        "count": 1,
        "total": 1,
        "limit": 20,
        "truncated": False,
    }
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(
        f"/api/v1/backup/nodes/{NODE_ID}/snapshots"
    )

    assert response.status_code == 200, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    assert fake_node.requests[-1]["path"] == "/backup/snapshots"


def test_backup_delete_proxy_uses_delete_and_preserves_policy(fake_node, tmp_path):
    snapshot_id = "c" * 64
    expected = {
        "ok": True,
        "deleted": snapshot_id,
        "pruned": True,
        "policy": "exact-snapshot-only",
    }
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).delete(
        f"/api/v1/backup/nodes/{NODE_ID}/snapshots/{snapshot_id}"
    )

    assert response.status_code == 200, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "DELETE"
    assert record["path"] == f"/backup/snapshots/{snapshot_id}"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_serial_proxies_forward_bounds_body_and_token_without_leak(fake_node, tmp_path):
    status_document = {
        "ok": True,
        "supported": True,
        "configured": True,
        "connected": True,
        "state": "connected",
        "device": "/dev/ttyUSB0",
        "line": {
            "baud_rate": 115200,
            "data_bits": 8,
            "parity": "none",
            "stop_bits": 1,
        },
        "bytes_in": 8,
        "bytes_out": 5,
        "buffer": {"start": 0, "end": 8, "bytes": 8, "capacity": 262144},
        "limits": {
            "max_read_bytes": 65536,
            "max_write_bytes": 65536,
            "default_stream_idle_ms": 15000,
            "max_stream_idle_ms": 120000,
        },
        "last_error": None,
    }
    read_document = {
        "ok": True,
        "supported": True,
        "configured": True,
        "connected": True,
        "offset": 0,
        "next": 4,
        "bytes": 4,
        "data": "Ym9vdA==",
        "encoding": "base64",
        "dropped": False,
        "has_more": False,
        "buffer": {"start": 0, "end": 4, "bytes": 4, "capacity": 262144},
    }
    write_document = {
        "ok": True,
        "supported": True,
        "configured": True,
        "connected": True,
        "bytes": 2,
        "encoding": "hex",
        "bytes_out": 7,
        "buffer": {"start": 0, "end": 0, "bytes": 0, "capacity": 262144},
    }
    state_document = {
        "ok": True,
        "connected": True,
        "port": "/dev/ttyUSB0",
        "baud": 115200,
        "buffer_lines": ["boot"],
    }
    buffer_document = {"ok": True, "lines": [{"ts": 123.5, "text": "boot"}]}
    text_document = b"boot\n"
    send_document = {"ok": True}

    def responder(method, record):
        if record["path"].startswith("/serial/status"):
            return 200, status_document, "application/json"
        if record["path"].startswith("/serial/read"):
            return 200, read_document, "application/json"
        if record["path"].startswith("/serial/write"):
            return 200, write_document, "application/json"
        if record["path"].startswith("/serial/state"):
            return 200, state_document, "application/json"
        if record["path"].startswith("/serial/buffer"):
            return 200, buffer_document, "application/json"
        if record["path"].startswith("/serial/text"):
            return 200, text_document, "text/plain; charset=utf-8"
        if record["path"].startswith("/serial/send"):
            return 200, send_document, "application/json"
        return 200, {"ok": True}, "application/json"

    fake_node.responder = responder
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)

    status = client.get(f"/api/v1/nodes/{NODE_ID}/serial/status")
    assert status.status_code == 200, status.text
    assert status.json() == status_document

    read = client.get(
        f"/api/v1/nodes/{NODE_ID}/serial/read", params={"max": 4, "since": 0}
    )
    assert read.status_code == 200, read.text
    assert read.json() == read_document
    assert fake_node.requests[-1]["path"] == "/serial/read?max=4&since=0"

    write = client.post(
        f"/api/v1/nodes/{NODE_ID}/serial/write", json={"hex": "0a0d"}
    )
    assert write.status_code == 200, write.text
    assert write.json() == write_document
    assert fake_node.requests[-1]["body"] == {"hex": "0a0d"}
    assert fake_node.requests[-1]["headers"]["authorization"] == f"Bearer {TOKEN}"

    state = client.get(f"/api/v1/nodes/{NODE_ID}/serial/state")
    assert state.status_code == 200, state.text
    assert state.json() == state_document

    buffer_response = client.get(
        f"/api/v1/nodes/{NODE_ID}/serial/buffer",
        params={"lines": 12, "ignored": "must-not-forward"},
    )
    assert buffer_response.status_code == 200, buffer_response.text
    assert buffer_response.json() == buffer_document
    assert fake_node.requests[-1]["path"] == "/serial/buffer?lines=12"

    text_response = client.get(
        f"/api/v1/nodes/{NODE_ID}/serial/text",
        params={"lines": 12, "ignored": "must-not-forward"},
    )
    assert text_response.status_code == 200, text_response.text
    assert text_response.content == text_document
    assert fake_node.requests[-1]["path"] == "/serial/text?lines=12"

    send = client.post(
        f"/api/v1/nodes/{NODE_ID}/serial/send", json={"text": "boot\n"}
    )
    assert send.status_code == 200, send.text
    assert send.json() == send_document
    assert fake_node.requests[-1]["path"] == "/serial/send"
    assert fake_node.requests[-1]["body"] == {"text": "boot\n"}
    assert fake_node.requests[-1]["headers"]["authorization"] == f"Bearer {TOKEN}"
    assert TOKEN not in (
        status.text
        + read.text
        + write.text
        + state.text
        + buffer_response.text
        + text_response.text
        + send.text
    )


def test_serial_send_rejects_malformed_or_non_object_json(
    fake_node, tmp_path
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    client = _client(app)
    url = f"/api/v1/nodes/{NODE_ID}/serial/send"

    malformed = client.post(
        url, content=b"{", headers={"content-type": "application/json"}
    )
    assert malformed.status_code == 400
    assert malformed.json()["detail"] == "Serial send body must be valid JSON"

    non_object = client.post(url, json=["boot"])
    assert non_object.status_code == 400
    assert non_object.json()["detail"] == "Serial send body must be a JSON object"
    assert fake_node.requests == []


def test_serial_proxy_routes_enforce_read_and_write_scopes(
    fake_node, tmp_path, monkeypatch
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["read", "write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)

    read_response = client.get(
        f"/api/v1/nodes/{NODE_ID}/serial/state",
        headers={"Authorization": "Bearer read-token"},
    )
    assert read_response.status_code == 200, read_response.text

    denied_write = client.post(
        f"/api/v1/nodes/{NODE_ID}/serial/send",
        json={"text": "boot"},
        headers={"Authorization": "Bearer read-token"},
    )
    assert denied_write.status_code == 403, denied_write.text
    assert len(fake_node.requests) == 1

    write_response = client.post(
        f"/api/v1/nodes/{NODE_ID}/serial/send",
        json={"text": "boot"},
        headers={"Authorization": "Bearer write-token"},
    )
    assert write_response.status_code == 200, write_response.text
    assert fake_node.requests[-1]["method"] == "POST"
    assert fake_node.requests[-1]["path"] == "/serial/send"

    for action, body in (
        ("break", {"duration_ms": 100}),
        ("dial", {"command": "ATD123", "timeout_ms": 1000}),
    ):
        denied = client.post(
            f"/api/v1/nodes/{NODE_ID}/serial/{action}",
            json=body,
            headers={"Authorization": "Bearer read-token"},
        )
        assert denied.status_code == 403, denied.text

        allowed = client.post(
            f"/api/v1/nodes/{NODE_ID}/serial/{action}",
            json=body,
            headers={"Authorization": "Bearer write-token"},
        )
        assert allowed.status_code == 200, allowed.text
        assert fake_node.requests[-1]["path"] == f"/serial/{action}"


def test_thermal_proxy_routes_enforce_read_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)

    allowed = client.get(
        f"/api/v1/nodes/{NODE_ID}/thermal/status",
        headers={"Authorization": "Bearer read-token"},
    )
    assert allowed.status_code == 200, allowed.text
    assert fake_node.requests[-1]["path"] == "/api/v1/thermal/status"

    denied = client.get(
        f"/api/v1/nodes/{NODE_ID}/thermal/fans",
        headers={"Authorization": "Bearer write-token"},
    )
    assert denied.status_code == 403, denied.text
    assert fake_node.requests[-1]["path"] == "/api/v1/thermal/status"


def test_thermal_proxy_preserves_typed_node_errors(fake_node, tmp_path):
    expected = {
        "ok": False,
        "code": "thermal.hwmon-unavailable",
        "error": "hwmon could not be read",
    }
    fake_node.responder = lambda _method, _record: (
        503,
        expected,
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/thermal/status")

    assert response.status_code == 503
    assert response.json() == expected


@pytest.mark.parametrize(
    "node_status,code",
    [
        (503, "serial.not-configured"),
        (503, "serial.device-missing"),
        (403, "serial.permission-denied"),
        (409, "serial.device-busy"),
        (400, "serial.invalid-hex"),
        (413, "serial.payload-too-large"),
    ],
)
def test_serial_proxy_preserves_typed_errors(fake_node, tmp_path, node_status, code):
    expected = {
        "ok": False,
        "supported": True,
        "configured": True,
        "code": code,
        "error": f"typed failure for {code}",
        "remediation": "fix the serial device",
    }
    fake_node.responder = lambda _method, _record: (
        node_status,
        expected,
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/serial/send", json={"text": "hello"}
    )

    assert response.status_code == node_status, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    assert fake_node.requests[-1]["headers"]["authorization"] == f"Bearer {TOKEN}"


@pytest.mark.parametrize(
    "action,body,code",
    [
        ("break", {"duration_ms": 125}, "serial.break-unavailable"),
        (
            "dial",
            {"command": "AT+CSQ", "timeout_ms": 9000, "expect": ["OK"]},
            "serial.dial-timeout",
        ),
    ],
)
def test_serial_break_and_dial_proxies_forward_and_preserve_errors(
    fake_node, tmp_path, action, body, code
):
    expected = {
        "ok": False,
        "supported": True,
        "code": code,
        "error": f"typed failure for {code}",
        "remediation": "check the serial device",
    }
    fake_node.responder = lambda _method, _record: (
        503 if action == "break" else 504,
        expected,
        "application/json",
    )
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/serial/{action}", json=body
    )

    assert response.status_code == (503 if action == "break" else 504)
    assert response.json() == expected
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == f"/serial/{action}"
    assert record["body"] == body
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


@pytest.mark.parametrize("action", ["break", "dial"])
@pytest.mark.parametrize(
    "payload,expected_status",
    [
        (b"{", 400),
        (b"[]", 400),
        (b'{"padding":"' + b"x" * 1100 + b'"}', 413),
    ],
)
def test_serial_break_and_dial_reject_invalid_or_oversized_bodies(
    fake_node, tmp_path, action, payload, expected_status
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/serial/{action}",
        content=payload,
        headers={"content-type": "application/json"},
    )

    assert response.status_code == expected_status, response.text
    assert fake_node.requests == []


def test_serial_stream_proxy_forwards_sse_and_token(fake_node, tmp_path):
    sse = b"event: data\ndata: {\"offset\":0,\"bytes\":4,\"data\":\"Ym9vdA==\"}\n\n"

    def responder(method, record):
        assert record["path"].startswith("/serial/stream?")
        return 200, sse, "text/event-stream"

    fake_node.responder = responder
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(
        f"/api/v1/nodes/{NODE_ID}/serial/stream",
        params={"since": 0, "idle_ms": 150},
    )

    assert response.status_code == 200, response.text
    assert response.headers["content-type"].startswith("text/event-stream")
    assert b"event: data" in response.content
    record = fake_node.requests[-1]
    assert record["path"] == "/serial/stream?since=0&idle_ms=150"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"
    assert TOKEN not in response.text


@pytest.mark.parametrize(
    "route,node_path,path_prefix,purpose",
    [
        (
            "serial/stream?since=0&idle_ms=150",
            "/serial/stream?since=0&idle_ms=150",
            "/serial/stream",
            "serial-stream",
        ),
        ("video?codec=mjpeg", "/video?codec=mjpeg", "/video", "node-video"),
        (
            "display/mjpeg?quality=70",
            "/display/mjpeg?quality=70",
            "/display/mjpeg",
            "display-mjpeg",
        ),
    ],
)
def test_node_streams_use_request_bound_core_edge_forward(
    tmp_path, monkeypatch, route, node_path, path_prefix, purpose
):
    import sys
    from types import ModuleType, SimpleNamespace

    calls = []
    exchange = SimpleNamespace(request_id="request-123")

    async def open_handle(contract, major, method, args, *, timeout_ms):
        calls.append((contract, major, method, args, timeout_ms))
        return {"handle": "scoped-handle"}

    exchange.call = open_handle
    capability = ModuleType("ozma_capability")
    asgi = ModuleType("ozma_capability.asgi")
    asgi.capability_context = lambda _request: exchange
    capability.asgi = asgi
    monkeypatch.setitem(sys.modules, "ozma_capability", capability)
    monkeypatch.setitem(sys.modules, "ozma_capability.asgi", asgi)

    app, state = _build_app(43123, tmp_path, global_token=TOKEN)
    state.core_node_http = object()

    @app.middleware("http")
    async def add_core_context(request, call_next):
        request.scope.setdefault("extensions", {})["ozma.capability"] = exchange
        return await call_next(request)

    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/{route}")

    assert response.status_code == 200
    assert response.headers["ozma-node-forward"] == "scoped-handle"
    assert response.headers["ozma-node-path"] == node_path
    assert calls == [
        (
            "org.ozma.controller.core",
            1,
            "nodes.credential.open",
            {
                "node_id": NODE_ID,
                "methods": ["GET"],
                "path_prefix": path_prefix,
                "ttl_ms": 300_000,
                "max_uses": 1,
                "for_request": "request-123",
                "purpose": purpose,
            },
            5_000,
        )
    ]


def test_node_video_stream_forwards_query_auth_and_closes_upstream(
    tmp_path, monkeypatch
):
    import httpx

    class FakeResponse:
        status_code = 206
        headers = {
            "content-type": "multipart/x-mixed-replace; boundary=frame-boundary",
            "cache-control": "no-store",
            "x-ozma-codec": "mjpeg",
        }

        def __init__(self):
            self.closed = False

        async def aiter_bytes(self):
            yield b"ts-one"
            yield b"ts-two"

        async def aclose(self):
            self.closed = True

    class FakeClient:
        def __init__(self, **kwargs):
            self.kwargs = kwargs
            self.closed = False

        def build_request(self, method, url, headers):
            self.request = (method, url, headers)
            return self.request

        async def send(self, request, stream):
            self.sent = (request, stream)
            return self.response

        async def aclose(self):
            self.closed = True

    client = FakeClient()
    client.response = FakeResponse()
    monkeypatch.setattr(httpx, "AsyncClient", lambda **kwargs: client)
    app, state = _build_app(43123, tmp_path, global_token=TOKEN)
    state.nodes[NODE_ID].host = "2001:db8::44"

    response = _client(app).get(
        f"/api/v1/nodes/{NODE_ID}/video",
        params={"codec": "mjpeg", "fps": "30", "quality": "70", "bitrate": "4000", "console": "Console_1"},
    )

    assert response.status_code == 206
    assert response.headers["content-type"] == "multipart/x-mixed-replace; boundary=frame-boundary"
    assert response.headers["x-ozma-codec"] == "mjpeg"
    assert response.content == b"ts-onets-two"
    method, url, headers = client.request
    assert method == "GET"
    assert url == (
        "http://[2001:db8::44]:43123/video?codec=mjpeg&fps=30&quality=70"
        "&bitrate=4000&console=Console_1"
    )
    assert headers["Authorization"] == f"Bearer {TOKEN}"
    assert client.response.closed and client.closed


@pytest.mark.parametrize(
    "query",
    [
        {"unknown": "1"},
        {"codec": "vp9"},
        {"fps": "fast"},
        {"fps": "18446744073709551616"},
        {"bitrate": "-1"},
        {"console": "bad\nvalue"},
    ],
)
def test_node_video_stream_rejects_invalid_query_without_upstream(
    fake_node, tmp_path, query
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/video", params=query)
    assert response.status_code == 400
    assert fake_node.requests == []


def test_node_video_stream_rejects_duplicate_query_without_upstream(fake_node, tmp_path):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    response = _client(app).get(
        f"/api/v1/nodes/{NODE_ID}/video", params=[("fps", "10"), ("fps", "20")]
    )
    assert response.status_code == 400
    assert fake_node.requests == []


def test_node_video_stream_preserves_typed_error(tmp_path, monkeypatch):
    import httpx

    payload = {
        "ok": False,
        "code": "video.encoder_unavailable",
        "error": "No H.264 encoder is available.",
        "remediation": "Install a supported encoder.",
    }

    class FakeResponse:
        status_code = 503
        headers = {"content-type": "application/json"}

        def __init__(self):
            self.closed = False

        async def aread(self):
            return json.dumps(payload).encode()

        async def aclose(self):
            self.closed = True

    class FakeClient:
        response = FakeResponse()

        def __init__(self, **_kwargs):
            self.closed = False

        def build_request(self, method, url, headers):
            return (method, url, headers)

        async def send(self, _request, stream):
            assert stream is True
            return self.response

        async def aclose(self):
            self.closed = True

    client = FakeClient()
    monkeypatch.setattr(httpx, "AsyncClient", lambda **_kwargs: client)
    app, _ = _build_app(43123, tmp_path, global_token=TOKEN)
    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/video?codec=h264")
    assert response.status_code == 503
    assert response.json() == payload
    assert client.response.closed and client.closed


@pytest.mark.asyncio
async def test_node_video_stream_closes_upstream_when_consumer_cancels(
    tmp_path, monkeypatch
):
    import httpx
    from starlette.requests import Request

    class FakeResponse:
        status_code = 200
        headers = {"content-type": "video/mp2t"}

        def __init__(self):
            self.closed = False

        async def aiter_bytes(self):
            yield b"first chunk"
            yield b"second chunk"

        async def aclose(self):
            self.closed = True

    class FakeClient:
        def __init__(self, **_kwargs):
            self.response = FakeResponse()
            self.closed = False

        def build_request(self, method, url, headers):
            return (method, url, headers)

        async def send(self, _request, stream):
            assert stream is True
            return self.response

        async def aclose(self):
            self.closed = True

    client = FakeClient()
    monkeypatch.setattr(httpx, "AsyncClient", lambda **_kwargs: client)
    app, _ = _build_app(43123, tmp_path, global_token=TOKEN)
    route = next(
        route for route in app.routes
        if getattr(route, "path", None) == "/api/v1/nodes/{node_id}/video"
    )
    request = Request(
        {
            "type": "http",
            "http_version": "1.1",
            "method": "GET",
            "scheme": "http",
            "path": f"/api/v1/nodes/{NODE_ID}/video",
            "raw_path": f"/api/v1/nodes/{NODE_ID}/video".encode(),
            "query_string": b"",
            "headers": [],
            "server": ("testserver", 80),
            "client": ("testclient", 123),
        }
    )
    request.state.auth = AuthContext(
        authenticated=True, scopes=["read"], source_ip="test", auth_method="test"
    )
    streaming = await route.endpoint(request, NODE_ID)
    iterator = streaming.body_iterator
    assert await anext(iterator) == b"first chunk"
    await iterator.aclose()
    assert client.response.closed and client.closed


def test_node_display_mjpeg_forwards_query_auth_and_streams(tmp_path, monkeypatch):
    import httpx

    class FakeResponse:
        status_code = 200
        headers = {"content-type": "multipart/x-mixed-replace; boundary=frame"}
        async def aiter_bytes(self):
            yield b"jpeg-frame"
        async def aclose(self):
            self.closed = True

    class FakeClient:
        def __init__(self, **_kwargs):
            self.response = FakeResponse()
        def build_request(self, method, url, headers):
            self.request = (method, url, headers)
            return self.request
        async def send(self, _request, stream):
            assert stream is True
            return self.response
        async def aclose(self):
            self.closed = True

    client = FakeClient()
    monkeypatch.setattr(httpx, "AsyncClient", lambda **_kwargs: client)
    app, state = _build_app(43123, tmp_path, global_token=TOKEN)
    state.nodes[NODE_ID].host = "2001:db8::44"
    response = _client(app).get(
        f"/api/v1/nodes/{NODE_ID}/display/mjpeg",
        params={"fps": "15", "quality": "70", "console": "Console_1"},
    )
    assert response.status_code == 200
    assert response.content == b"jpeg-frame"
    method, url, headers = client.request
    assert method == "GET"
    assert url == "http://[2001:db8::44]:43123/display/mjpeg?fps=15&quality=70&console=Console_1"
    assert headers["Authorization"] == f"Bearer {TOKEN}"


@pytest.mark.parametrize("query", [{"unknown": "1"}, {"fps": "fast"}, {"quality": "-1"}, {"console": "bad\nvalue"}])
def test_node_display_mjpeg_rejects_invalid_query_without_upstream(fake_node, tmp_path, query):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    response = _client(app).get(f"/api/v1/nodes/{NODE_ID}/display/mjpeg", params=query)
    assert response.status_code == 400
    assert fake_node.requests == []


def test_node_video_stream_requires_read_scope(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1], tmp_path, global_token=TOKEN,
        auth_enabled=True, mesh_ca=mesh_ca,
    )
    client = _client(app)
    path = f"/api/v1/nodes/{NODE_ID}/video"
    denied = client.get(path, headers={"Authorization": "Bearer write-token"})
    allowed = client.get(path, headers={"Authorization": "Bearer read-token"})
    assert denied.status_code == 403
    assert allowed.status_code == 200
    assert len(fake_node.requests) == 1
    assert fake_node.requests[0]["path"] == "/video"
    assert fake_node.requests[0]["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_backup_init_proxy_preserves_typed_missing_binary(fake_node, tmp_path):
    expected = {
        "ok": False,
        "supported": True,
        "code": "backup.restic-missing",
        "error": "the restic binary is not available",
        "remediation": "Install restic or point --backup-restic at an executable.",
    }
    fake_node.responder = lambda _method, _record: (503, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(f"/api/v1/backup/nodes/{NODE_ID}/init")

    assert response.status_code == 503, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    assert fake_node.requests[-1]["path"] == "/backup/init"


def test_backup_stats_proxy_preserves_repository_statistics(fake_node, tmp_path):
    expected = {
        "ok": True,
        "supported": True,
        "repo": {"path": "/srv/ozma-backup", "state": "ready"},
        "snapshots": {"count": 2},
        "unique": {"size_bytes": 900, "file_count": 3},
        "restore": {"size_bytes": 1200, "file_count": 4},
        "repository": {
            "size_bytes": 700,
            "uncompressed_size_bytes": 1000,
            "blob_count": 5,
            "compression_ratio": 1.4,
            "compression_space_saving_percent": 30.0,
        },
        "measured_with": "restic-stats",
        "generated_at": 1,
    }
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/backup/nodes/{NODE_ID}/stats")

    assert response.status_code == 200, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "GET"
    assert record["path"] == "/backup/stats"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_backup_verify_proxy_forwards_subset_and_preserves_typed_failure(
    fake_node, tmp_path
):
    expected = {
        "ok": False,
        "supported": True,
        "code": "backup.subset-invalid",
        "error": "the read-data subset must be between 1 and 5 percent",
        "remediation": "Send read_data_percent between 1 and 5.",
    }
    fake_node.responder = lambda _method, _record: (400, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/backup/nodes/{NODE_ID}/verify",
        json={"read_data_percent": 9},
    )

    assert response.status_code == 400, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/backup/verify"
    assert record["body"] == {"read_data_percent": 9}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_backup_estimate_proxy_forwards_paths_and_preserves_typed_unsupported(
    fake_node, tmp_path
):
    expected = {
        "ok": False,
        "supported": False,
        "code": "backup.unsupported",
        "capability": "backup",
        "error": "estimate is not implemented",
    }
    fake_node.responder = lambda _method, _record: (501, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/backup/nodes/{NODE_ID}/estimate",
        json={"paths": ["/srv/data"]},
    )

    assert response.status_code == 501, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/backup/estimate"
    assert record["body"] == {"paths": ["/srv/data"]}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_bluetooth_status_proxy_preserves_real_json_without_token_leak(
    fake_node, tmp_path
):
    expected = {
        "ok": True,
        "supported": True,
        "configured": True,
        "available": True,
        "program": "/usr/bin/bluetoothctl",
        "adapter": "80:84:89:F6:E2:E8",
        "adapters": [
            {
                "address": "80:84:89:F6:E2:E8",
                "name": "SFFPC",
                "default": True,
                "powered": True,
                "discoverable": False,
                "discovering": False,
                "pairable": True,
            }
        ],
        "discovering": False,
        "scan": {"active": False, "default_seconds": 8, "max_seconds": 15},
    }
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(
        f"/api/v1/nodes/{NODE_ID}/bluetooth/status"
    )

    assert response.status_code == 200, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "GET"
    assert record["path"] == "/bluetooth/status"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_bluetooth_scan_proxy_forwards_bounds_and_preserves_typed_timeout(
    fake_node, tmp_path
):
    expected = {
        "ok": False,
        "supported": True,
        "configured": True,
        "available": False,
        "code": "bluetooth.timeout",
        "error": "bluetoothctl bluetoothctl timed out",
        "remediation": "Retry with a shorter scan.",
    }
    fake_node.responder = lambda _method, _record: (504, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/bluetooth/scan",
        json={"duration_seconds": 15},
    )

    assert response.status_code == 504, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/bluetooth/scan"
    assert record["body"] == {"duration_seconds": 15}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_bluetooth_pair_proxy_preserves_typed_invalid_address(fake_node, tmp_path):
    expected = {
        "ok": False,
        "supported": True,
        "configured": True,
        "available": False,
        "code": "bluetooth.invalid-address",
        "error": "the Bluetooth address is invalid; expected AA:BB:CC:DD:EE:FF",
        "remediation": "Send exactly one six-octet MAC address.",
    }
    fake_node.responder = lambda _method, _record: (400, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/bluetooth/pair",
        json={"address": "not-a-mac"},
    )

    assert response.status_code == 400, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["path"] == "/bluetooth/pair"
    assert record["body"] == {"address": "not-a-mac"}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_bluetooth_forget_proxy_preserves_typed_unavailable(fake_node, tmp_path):
    expected = {
        "ok": False,
        "supported": True,
        "configured": False,
        "available": False,
        "code": "bluetooth.not-configured",
        "error": "Bluetooth is not configured on this node",
        "remediation": "Start the node with --bluetooth.",
    }
    fake_node.responder = lambda _method, _record: (503, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/bluetooth/forget",
        json={"address": "AA:BB:CC:DD:EE:FF"},
    )

    assert response.status_code == 503, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/bluetooth/forget"
    assert record["body"] == {"address": "AA:BB:CC:DD:EE:FF"}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


@pytest.mark.parametrize(
    "method,controller_path,body,node_path,node_body",
    [
        (
            "POST",
            "power",
            {"powered": True},
            "/bluetooth/power",
            {"powered": True},
        ),
        (
            "POST",
            "trust",
            {"address": "AA:BB:CC:DD:EE:FF", "trusted": False},
            "/bluetooth/trust",
            {"address": "AA:BB:CC:DD:EE:FF", "trusted": False},
        ),
        (
            "GET",
            "a2dp?address=AA%3ABB%3ACC%3ADD%3AEE%3AFF&profile=ignored",
            None,
            "/bluetooth/a2dp?address=AA%3ABB%3ACC%3ADD%3AEE%3AFF&profile=ignored",
            None,
        ),
        (
            "POST",
            "a2dp",
            {"address": "AA:BB:CC:DD:EE:FF", "profile": "a2dp-sink"},
            "/bluetooth/a2dp",
            {"address": "AA:BB:CC:DD:EE:FF", "profile": "a2dp-sink"},
        ),
    ],
)
def test_bluetooth_control_proxies_forward_body_and_query(
    fake_node, tmp_path, method, controller_path, body, node_path, node_body
):
    expected = {"ok": True, "action": controller_path.split("?")[0]}
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    url = f"/api/v1/nodes/{NODE_ID}/bluetooth/{controller_path}"
    response = (
        _client(app).get(url)
        if method == "GET"
        else _client(app).post(url, json=body)
    )

    assert response.status_code == 200, response.text
    assert response.json() == expected
    record = fake_node.requests[-1]
    assert record["method"] == method
    assert record["path"] == node_path
    assert record["body"] == node_body
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_bluetooth_control_proxies_enforce_scopes(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["read", "write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    base = f"/api/v1/nodes/{NODE_ID}/bluetooth"
    read_status = client.get(
        f"{base}/a2dp?address=AA%3ABB%3ACC%3ADD%3AEE%3AFF",
        headers={"Authorization": "Bearer read-token"},
    )
    assert read_status.status_code == 200, read_status.text
    for path, body in (
        ("power", {"powered": True}),
        ("trust", {"address": "AA:BB:CC:DD:EE:FF", "trusted": True}),
        ("a2dp", {"address": "AA:BB:CC:DD:EE:FF", "profile": "a2dp-sink"}),
    ):
        denied_write = client.post(
            f"{base}/{path}",
            json=body,
            headers={"Authorization": "Bearer read-token"},
        )
        allowed_write = client.post(
            f"{base}/{path}",
            json=body,
            headers={"Authorization": "Bearer write-token"},
        )
        assert denied_write.status_code == 403, denied_write.text
        assert allowed_write.status_code == 200, allowed_write.text
    assert [record["path"] for record in fake_node.requests] == [
        "/bluetooth/a2dp?address=AA%3ABB%3ACC%3ADD%3AEE%3AFF",
        "/bluetooth/power",
        "/bluetooth/trust",
        "/bluetooth/a2dp",
    ]


def test_local_bluetooth_routes_enforce_scopes(fake_node, tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["read", "write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    reader = {"Authorization": "Bearer read-token"}
    writer = {"Authorization": "Bearer write-token"}

    assert client.get("/api/v1/bluetooth/devices", headers=reader).status_code == 200
    assert client.get("/api/v1/bluetooth/pair-keys", headers=reader).status_code == 200
    for path, body in (
        ("discover", {}),
        ("pair", {"address": "AA:BB:CC:DD:EE:FF"}),
        ("connect", {"address": "AA:BB:CC:DD:EE:FF"}),
        ("disconnect", {"address": "AA:BB:CC:DD:EE:FF"}),
        ("pair-keys/import", {}),
        ("pair-keys/push-to-node", {}),
    ):
        assert client.post(f"/api/v1/bluetooth/{path}", json=body, headers=reader).status_code == 403
        assert client.post(f"/api/v1/bluetooth/{path}", json=body, headers=writer).status_code == 503
    assert client.post(
        "/api/v1/bluetooth/pair-keys/export",
        json={"address": "AA:BB:CC:DD:EE:FF"},
        headers=reader,
    ).status_code == 503
    assert client.post(
        "/api/v1/bluetooth/pair-keys/export",
        json={"address": "AA:BB:CC:DD:EE:FF"},
        headers=writer,
    ).status_code == 503


@pytest.mark.parametrize(
    "controller_path,body",
    [
        ("power", b"{"),
        ("power", b"[]"),
        ("power", b'{"powered":"yes"}'),
        ("trust", b'{"address":null}'),
        ("a2dp", b'{"profile":false}'),
        ("power", b'{"powered":true}' + b" " * 8192),
    ],
)
def test_bluetooth_control_proxies_reject_malformed_bodies(
    fake_node, tmp_path, controller_path, body
):
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/bluetooth/{controller_path}",
        content=body,
        headers={"content-type": "application/json"},
    )

    assert response.status_code in (400, 413), response.text
    assert fake_node.requests == []


def test_bluetooth_control_proxy_preserves_typed_unsupported(fake_node, tmp_path):
    expected = {
        "ok": False,
        "supported": False,
        "configured": False,
        "available": False,
        "code": "bluetooth.not-configured",
        "error": "Bluetooth is not configured on this node",
        "remediation": "Start the node with --bluetooth.",
    }
    fake_node.responder = lambda _method, _record: (503, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        f"/api/v1/nodes/{NODE_ID}/bluetooth/power", json={"powered": True}
    )

    assert response.status_code == 503, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    assert fake_node.requests[-1]["path"] == "/bluetooth/power"


def test_audio_nodes_proxy_preserves_real_graph_json(fake_node, tmp_path):
    expected = {
        "ok": True,
        "available": True,
        "backend": "pipewire",
        "nodes": [
            {
                "id": 42,
                "name": "ozma-vm1",
                "description": "Ozma VM 1",
                "media_class": "Audio/Sink",
                "default": True,
                "state": "RUNNING",
                "mute": False,
                "volume_percent": 75.0,
                "monitor_source": "ozma-vm1.monitor",
                "monitor_of_sink": None,
            }
        ],
        "streams": [],
        "links": [],
        "default_sink": "ozma-vm1",
        "default_source": "ozma-vm1.monitor",
        "truncated": False,
        "links_available": False,
    }
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(f"/api/v1/audio/nodes?node_id={NODE_ID}")

    assert response.status_code == 200, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "GET"
    assert record["path"] == "/audio/nodes"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_saved_audio_route_controls_proxy_forwards_channel_map_fields(fake_node, tmp_path):
    expected = {
        "ok": True,
        "route_id": "route-one",
        "channel_map": [1, 0],
        "experimental": True,
        "applies_routes": False,
    }
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        "/api/v1/audio/routing-intent/route-one/controls",
        json={
            "node_id": NODE_ID,
            "gain_millidb": -3000,
            "muted": False,
            "channel_map": [1, 0],
        },
    )

    assert response.status_code == 200, response.text
    assert response.json() == expected
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/audio/routing-intent/route-one/controls"
    assert record["body"] == {
        "gain_millidb": -3000,
        "muted": False,
        "channel_map": [1, 0],
    }
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_room_correction_routes_enforce_read_and_write_scopes(
    fake_node, tmp_path, monkeypatch
):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        fake_node.server_address[1],
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}
    write_routes = [
        ("/api/v1/audio/room-correction/sweep", {"source": "monitor", "sink": "sink"}),
        (
            "/api/v1/audio/room-correction/profile",
            {"node_id": NODE_ID, "profile": {"id": "test", "bands": []}},
        ),
        ("/api/v1/audio/room-correction/profile?node_id=" + NODE_ID, None),
        ("/api/v1/audio/room-correction/measure", {"frequency_response": [[100, -1.0]]}),
        ("/api/v1/audio/room-correction/contribute", {"raw_response": [[100, -1.0]]}),
        ("/api/v1/audio/room-correction/apply", {"node_id": NODE_ID, "profile_id": "test"}),
        ("/api/v1/audio/room-correction/remove", {"node_id": NODE_ID}),
        ("/api/v1/audio/room-correction/play", {"node_id": NODE_ID, "track": "x"}),
        ("/api/v1/audio/room-correction/stop", {"node_id": NODE_ID}),
        ("/api/v1/audio/room-correction/play-sweep", {"sink": "sink"}),
        ("/api/v1/audio/room-correction/stop-sweep", {}),
        ("/api/v1/audio/room-correction/profiles/test", None),
    ]
    for path, body in write_routes:
        denied = (
            client.delete(path, headers=read_headers)
            if body is None
            else client.post(path, json=body, headers=read_headers)
        )
        assert denied.status_code == 403, (path, denied.text)
        allowed = (
            client.delete(path, headers=write_headers)
            if body is None
            else client.post(path, json=body, headers=write_headers)
        )
        assert allowed.status_code != 403, (path, allowed.text)

    for path in (
        f"/api/v1/audio/room-correction/node-audio?node_id={NODE_ID}",
        "/api/v1/audio/room-correction/usb-mics?q=usb",
        f"/api/v1/audio/room-correction/profile?node_id={NODE_ID}",
        "/api/v1/audio/room-correction/profiles",
        "/api/v1/audio/room-correction/status",
        "/api/v1/audio/room-correction/phone-models",
    ):
        denied = client.get(path, headers={"Authorization": "Bearer write-token"})
        assert denied.status_code == 403, (path, denied.text)
        allowed = client.get(path, headers=read_headers)
        assert allowed.status_code != 403, (path, allowed.text)

    for path, body in (
        ("/api/v1/audio/room-correction/detect-phone", {"user_agent": "Pixel"}),
    ):
        denied = client.post(path, json=body, headers={"Authorization": "Bearer write-token"})
        assert denied.status_code == 403, (path, denied.text)
        allowed = client.post(path, json=body, headers=read_headers)
        assert allowed.status_code != 403, (path, allowed.text)


def test_audio_sweep_proxy_passes_typed_error_and_forwards_bounds(fake_node, tmp_path):
    expected = {
        "ok": False,
        "available": False,
        "profile": None,
        "code": "audio.missing_command",
        "error": "audio routing command `pw-play` was not found",
        "remediation": "Install pipewire-bin.",
    }
    fake_node.responder = lambda _method, _record: (503, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        "/api/v1/audio/room-correction/sweep",
        json={
            "node_id": NODE_ID,
            "source": "ozma-vm1.monitor",
            "sink": "ozma-vm1",
            "start_hz": 30,
            "end_hz": 16000,
            "duration_secs": 3,
            "room_name": "Office",
        },
    )

    assert response.status_code == 503, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/audio/sweep"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"
    assert record["body"] == {
        "source": "ozma-vm1.monitor",
        "sink": "ozma-vm1",
        "start_hz": 30,
        "end_hz": 16000,
        "duration_secs": 3,
        "room_name": "Office",
    }


def test_audio_sweep_proxy_surfaces_node_disconnect_as_typed_502(fake_node, tmp_path):
    app, _ = _build_app(_unused_port(), tmp_path, global_token=TOKEN)

    response = _client(app).post(
        "/api/v1/audio/room-correction/sweep",
        json={"node_id": NODE_ID, "source": "monitor", "sink": "sink"},
    )

    assert response.status_code == 502, response.text
    body = response.json()
    assert body["ok"] is False
    assert body["available"] is False
    assert body["code"] == "audio.proxy_failed"
    assert TOKEN not in response.text


def test_audio_profile_get_preserves_typed_node_error(fake_node, tmp_path):
    expected = {
        "ok": False,
        "available": False,
        "stored": False,
        "profile": None,
        "code": "audio-profile-store-unsupported",
        "error": "room-correction profile storage is not enabled on this node",
    }
    fake_node.responder = lambda _method, _record: (501, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).get(
        f"/api/v1/audio/room-correction/profile?node_id={NODE_ID}"
    )

    assert response.status_code == 501, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "GET"
    assert record["path"] == "/audio/room-correction/profile"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_audio_profile_put_forwards_without_node_id_and_preserves_errors(fake_node, tmp_path):
    expected = {
        "ok": False,
        "available": False,
        "stored": False,
        "profile": None,
        "code": "audio.invalid_spec",
        "error": "Invalid audio routing room profile id: must not be empty.",
    }
    fake_node.responder = lambda _method, _record: (400, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)
    profile = {"id": "", "name": "broken", "bands": [], "band_count": 0}

    response = _client(app).post(
        "/api/v1/audio/room-correction/profile",
        json={"node_id": NODE_ID, "profile": profile},
    )

    assert response.status_code == 400, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/audio/room-correction/profile"
    assert record["body"] == {"profile": profile}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_audio_profile_delete_proxies_delete_and_returns_body(fake_node, tmp_path):
    expected = {"ok": True, "available": True, "cleared": True, "backend": "pipewire"}
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).delete(
        f"/api/v1/audio/room-correction/profile?node_id={NODE_ID}"
    )

    assert response.status_code == 200, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "DELETE"
    assert record["path"] == "/audio/room-correction/profile"
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_audio_room_eq_apply_proxies_to_the_node_and_preserves_typed_errors(
    fake_node, tmp_path
):
    expected = {
        "ok": False,
        "available": False,
        "active": False,
        "code": "audio-eq-application-unsupported",
        "error": "room-correction EQ application is not enabled on this node",
        "remediation": "Start ozma-node with --audio-router pipewire and --audio-profile-dir.",
    }
    fake_node.responder = lambda _method, _record: (501, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        "/api/v1/audio/room-correction/apply",
        json={"node_id": NODE_ID, "profile_id": "sweep-test", "sink": "ozma-vm1"},
    )

    assert response.status_code == 501, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "POST"
    assert record["path"] == "/audio/room-correction/apply"
    assert record["body"] == {"profile_id": "sweep-test", "sink": "ozma-vm1"}
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_audio_room_eq_remove_proxies_delete_and_returns_the_node_body(
    fake_node, tmp_path
):
    expected = {
        "ok": True,
        "available": True,
        "active": False,
        "removed": True,
        "backend": "pipewire",
        "profile_id": "sweep-test",
        "eq_sink": "ozma-eq-sweep-test-1",
        "module_id": 7,
    }
    fake_node.responder = lambda _method, _record: (200, expected, "application/json")
    app, _ = _build_app(fake_node.server_address[1], tmp_path, global_token=TOKEN)

    response = _client(app).post(
        "/api/v1/audio/room-correction/remove", json={"node_id": NODE_ID}
    )

    assert response.status_code == 200, response.text
    assert response.json() == expected
    assert TOKEN not in response.text
    record = fake_node.requests[-1]
    assert record["method"] == "DELETE"
    assert record["path"] == "/audio/room-correction/apply"
    assert record["body"] is None
    assert record["headers"]["authorization"] == f"Bearer {TOKEN}"


def test_security_routes_require_matching_scope(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        status=lambda: {},
        list_nodes=lambda: [],
        revoke_node=lambda _node_id, _reason: True,
        controller_keypair=SimpleNamespace(public_key=b"test-public-key"),
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(
        0,
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    read_headers = {"Authorization": "Bearer read-token"}
    write_headers = {"Authorization": "Bearer write-token"}

    assert client.get("/api/v1/security/status", headers=read_headers).status_code == 200
    assert client.get("/api/v1/security/pending", headers=read_headers).status_code == 200
    assert client.get("/api/v1/security/status", headers=write_headers).status_code == 403
    assert client.get("/api/v1/security/pending", headers=write_headers).status_code == 403
    assert client.post("/api/v1/security/approve", json={}, headers=write_headers).status_code == 404
    assert client.post("/api/v1/security/revoke", json={}, headers=write_headers).status_code == 200


def test_wifi_audio_and_kdeconnect_routes_require_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["read", "write"]}
            if token == "write-token"
            else {"sub": "write-only", "scopes": ["write"]}
            if token == "write-only-token"
            else None
        ),
    )
    app, _ = _build_app(
        0,
        tmp_path,
        global_token=TOKEN,
        auth_enabled=True,
        mesh_ca=mesh_ca,
    )
    client = _client(app)
    reader = {"Authorization": "Bearer read-token"}
    writer = {"Authorization": "Bearer write-token"}
    write_only = {"Authorization": "Bearer write-only-token"}

    assert client.get("/api/v1/wifi-audio", headers=reader).status_code == 200
    assert client.get("/api/v1/kdeconnect/devices", headers=reader).status_code == 200
    assert client.get("/api/v1/wifi-audio", headers=write_only).status_code == 403
    assert client.get("/api/v1/kdeconnect/devices", headers=write_only).status_code == 403
    for path, body in (
        ("ping", {"message": "hello"}),
        ("find", {}),
        ("media", {"action": "play"}),
    ):
        url = f"/api/v1/kdeconnect/device-1/{path}"
        assert client.post(url, json=body, headers=reader).status_code == 403
        assert client.post(url, json=body, headers=writer).status_code == 503


def test_provisioning_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["read", "write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(0, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca)
    client = _client(app)
    reader = {"Authorization": "Bearer read-token"}
    writer = {"Authorization": "Bearer write-token"}
    read_paths = (
        "/api/v1/provisioning/status",
        "/api/v1/provisioning/bays",
        "/api/v1/provisioning/profiles",
        "/api/v1/provisioning/jobs",
    )
    write_calls = (
        ("/api/v1/provisioning/bays", {"id": "bay-1"}),
        ("/api/v1/provisioning/profiles", {"id": "profile-1"}),
        ("/api/v1/provisioning/jobs", {"profile_id": "profile-1"}),
        ("/api/v1/provisioning/directory/sync", {}),
    )
    for path in read_paths:
        assert client.get(path, headers=reader).status_code == 200
        assert client.get(path, headers=writer).status_code == 200
    for path, body in write_calls:
        assert client.post(path, json=body, headers=reader).status_code == 403
        assert client.post(path, json=body, headers=writer).status_code == 503


def test_guacamole_routes_require_matching_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(controller_keypair=SimpleNamespace(public_key=b"test-public-key"))
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(0, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca)
    client = _client(app)
    reader = {"Authorization": "Bearer read-token"}
    writer = {"Authorization": "Bearer write-token"}
    for path in (
        "/api/v1/guacamole/status",
        "/api/v1/guacamole/deployment",
        "/api/v1/guacamole/connections",
        "/api/v1/guacamole/users",
    ):
        assert client.get(path, headers=reader).status_code == 200
        assert client.get(path, headers=writer).status_code == 403
    for method, path, body in (
        ("post", "/api/v1/guacamole/deploy", {}),
        ("post", "/api/v1/guacamole/teardown", None),
        ("post", "/api/v1/guacamole/users", {"username": "u", "password": "p"}),
    ):
        call = getattr(client, method)
        kwargs = {"headers": reader}
        if body is not None:
            kwargs["json"] = body
        assert call(path, **kwargs).status_code == 403
        kwargs["headers"] = writer
        assert call(path, **kwargs).status_code == 503


def test_description_widget_and_screen_routes_require_scopes(tmp_path, monkeypatch):
    from types import SimpleNamespace

    mesh_ca = SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    )
    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]}
            if token == "read-token"
            else {"sub": "writer", "scopes": ["write"]}
            if token == "write-token"
            else None
        ),
    )
    app, _ = _build_app(0, tmp_path, global_token=TOKEN, auth_enabled=True, mesh_ca=mesh_ca)
    client = _client(app)
    reader = {"Authorization": "Bearer read-token"}
    writer = {"Authorization": "Bearer write-token"}
    read_routes = (
        ("/api/v1/descriptions", "get"),
        ("/api/v1/descriptions/describe", "post"),
        ("/api/v1/widget-packs", "get"),
        ("/api/v1/widget-packs/plain", "get"),
        ("/api/v1/layouts", "get"),
        ("/api/v1/screens", "get"),
    )
    write_routes = (
        ("/api/v1/descriptions/active", "post"),
        ("/api/v1/descriptions/install", "post"),
        ("/api/v1/widget-packs/plain/options", "post"),
        ("/api/v1/widget-packs/plain/theme", "post"),
        ("/api/v1/widget-packs/install", "post"),
        ("/api/v1/widget-packs/plain", "delete"),
        ("/api/v1/screens/screen-1/template", "post"),
    )
    for path, method in read_routes:
        if method == "get":
            denied = client.get(path, headers=writer)
            allowed = client.get(path, headers=reader)
        else:
            denied = client.post(path, json={}, headers=writer)
            allowed = client.post(path, json={}, headers=reader)
        assert denied.status_code == 403, (path, denied.text)
        assert allowed.status_code != 403, (path, allowed.text)
    for path, method in write_routes:
        if method == "delete":
            denied = client.delete(path, headers=reader)
            allowed = client.delete(path, headers=writer)
        else:
            denied = client.post(path, json={}, headers=reader)
            allowed = client.post(path, json={}, headers=writer)
        assert denied.status_code == 403, (path, denied.text)
        assert allowed.status_code != 403, (path, allowed.text)
