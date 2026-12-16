# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Controller contract tests for opt-in node clipboard synchronization."""

from __future__ import annotations

import pytest

from api import build_app
from auth import AuthConfig
from clipboard_sync import ClipboardSyncQueue
from scenarios import ScenarioManager
from state import AppState, NodeInfo

pytestmark = pytest.mark.unit


def _node(node_id: str, owner: str, token: str) -> NodeInfo:
    return NodeInfo(
        id=node_id, host="127.0.0.1", port=7331, role="compute", hw="test",
        fw_version="test", proto_version=1, capabilities=[], api_token=token,
        owner_id=owner,
    )


def _app(tmp_path):
    state = AppState(node_token_store_path=tmp_path / "node-tokens.json")
    state.nodes.update({
        "a": _node("a", "owner-1", "node-a"),
        "b": _node("b", "owner-1", "node-b"),
        "c": _node("c", "owner-2", "node-c"),
        "unowned": _node("unowned", "", "node-unowned"),
    })
    scenarios = ScenarioManager(tmp_path / "scenarios.json", state)
    app = build_app(state, scenarios, auth_config=AuthConfig(enabled=True))
    app.state.node_test_state = state
    return app


def test_node_bearer_upload_and_poll_are_owner_scoped(tmp_path):
    from fastapi.testclient import TestClient

    with TestClient(_app(tmp_path)) as client:
        uploaded = client.post(
            "/api/v1/clipboard/sync/nodes/a",
            headers={"Authorization": "Bearer node-a"},
            json={"revision": 1, "text": "private text"},
        )
        assert uploaded.status_code == 200
        assert uploaded.json() == {"ok": True, "cursor": 1}

        peer = client.get(
            "/api/v1/clipboard/sync/nodes/b?after=0",
            headers={"Authorization": "Bearer node-b"},
        )
        assert peer.status_code == 200
        assert peer.json()["updates"] == [
            {"cursor": 1, "source_node": "a", "text": "private text"}
        ]

        origin = client.get(
            "/api/v1/clipboard/sync/nodes/a?after=0",
            headers={"Authorization": "Bearer node-a"},
        )
        other_owner = client.get(
            "/api/v1/clipboard/sync/nodes/c?after=0",
            headers={"Authorization": "Bearer node-c"},
        )
        assert origin.json()["updates"] == []
        assert other_owner.json()["updates"] == []

        # A peer echoing the update advances its own revision without a new
        # cursor/event, so polling cannot create a feedback loop.
        echo = client.post(
            "/api/v1/clipboard/sync/nodes/b",
            headers={"Authorization": "Bearer node-b"},
            json={"revision": 1, "text": "private text"},
        )
        assert echo.json() == {"ok": True, "cursor": 1}


def test_node_sync_requires_exact_node_token_and_explicit_owner(tmp_path):
    from fastapi.testclient import TestClient

    with TestClient(_app(tmp_path)) as client:
        path = "/api/v1/clipboard/sync/nodes/a"
        assert client.get(path).status_code == 401
        assert client.get(path, headers={"Authorization": "Bearer node-b"}).status_code == 401
        assert client.get(
            "/api/v1/clipboard/sync/nodes/unowned",
            headers={"Authorization": "Bearer node-unowned"},
        ).status_code == 403


def test_capability_mode_uses_the_core_authenticated_node_principal(
    tmp_path, monkeypatch
):
    import sys
    from types import SimpleNamespace
    from types import ModuleType

    from fastapi.testclient import TestClient

    capability = ModuleType("ozma_capability")
    asgi = ModuleType("ozma_capability.asgi")
    asgi.capability_context = lambda request: request.scope["extensions"][
        "ozma.capability"
    ]
    capability.asgi = asgi
    monkeypatch.setitem(sys.modules, "ozma_capability", capability)
    monkeypatch.setitem(sys.modules, "ozma_capability.asgi", asgi)

    app = _app(tmp_path)
    app.state.node_test_state.core_node_http = object()
    principal = {"kind": "node", "id": "a"}

    @app.middleware("http")
    async def add_core_identity(request, call_next):
        request.scope.setdefault("extensions", {})["ozma.capability"] = (
            SimpleNamespace(principal=principal)
        )
        return await call_next(request)

    with TestClient(app) as client:
        uploaded = client.post(
            "/api/v1/clipboard/sync/nodes/a",
            json={"revision": 1, "text": "core-authenticated"},
        )
        assert uploaded.status_code == 200

        principal = {"kind": "node", "id": "b"}
        denied = client.get("/api/v1/clipboard/sync/nodes/a?after=0")
        assert denied.status_code == 401


def test_sync_queue_is_bounded_and_rejects_stale_or_unsafe_content():
    queue = ClipboardSyncQueue(max_events_per_owner=2)
    queue.publish("owner", "a", 1, "one")
    queue.publish("owner", "a", 2, "two")
    queue.publish("owner", "a", 3, "three")
    cursor, events = queue.poll("owner", "b", 0)
    assert cursor == 3
    assert len(queue._events["owner"]) == 2
    assert [event.text for event in events] == ["three"]
    with pytest.raises(ValueError, match="already used"):
        queue.publish("owner", "a", 3, "different")
    assert queue.publish("owner", "a", 1, "clock reset") == 4
    with pytest.raises(ValueError, match="NUL"):
        queue.publish("owner", "a", 4, "bad\x00text")
    with pytest.raises(ValueError, match="exceeds"):
        queue.publish("owner", "a", 4, "x" * (64 * 1024 + 1))
