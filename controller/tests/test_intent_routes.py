import json
from types import SimpleNamespace
from unittest.mock import Mock, call

import pytest

from controller.intent_routes import observed_routes
from controller.stream_router import StreamInput, StreamOutput, StreamRoute


def test_active_counts_only_without_endpoint_inference():
    route = StreamRoute(
        id="rtsp://user:secret@example.invalid/private", name="private name",
        input=StreamInput("node-a", "rtsp", host="private", path="/dev/video0",
                          username="user", password="secret"),
        outputs=[StreamOutput("node-b", "hls", path="/private/file"),
                 StreamOutput("second", "rtmp", path="rtmp://private")],
        active=True,
    ).to_dict()
    router = Mock()
    router.list_routes.return_value = [route, dict(route, active=False)]
    state = SimpleNamespace(stream_router=router, nodes={"node-a": {}, "node-b": {}})
    before = json.dumps(router.list_routes.return_value)
    assert json.loads(json.dumps(observed_routes(state))) == {
        "evidence": "stream_router.active",
        "active_route_count": 1,
        "active_output_count": 2,
        "device_bindings": [],
    }
    assert router.mock_calls == [call.list_routes()]
    assert json.dumps(router.list_routes.return_value) == before


def test_observed_empty():
    state = SimpleNamespace(stream_router=SimpleNamespace(list_routes=lambda: []))
    assert observed_routes(state) == {
        "evidence": "stream_router.active",
        "active_route_count": 0,
        "active_output_count": 0,
        "device_bindings": [],
    }


@pytest.mark.parametrize("router", [
    None,
    SimpleNamespace(list_routes=Mock(side_effect=RuntimeError("rtsp://private"))),
    SimpleNamespace(list_routes=lambda: [{"active": "false", "outputs": []}]),
    SimpleNamespace(list_routes=lambda: [{"active": True, "outputs": "/private"}]),
])
def test_unavailable_or_invalid_is_unknown(router):
    assert observed_routes(SimpleNamespace(stream_router=router)) == {
        "evidence": "unavailable",
        "active_route_count": None,
        "active_output_count": None,
        "device_bindings": [],
    }
