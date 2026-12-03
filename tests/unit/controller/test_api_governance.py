# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Controller API governance: scope guard, input WS auth, GraphQL flag,
route uniqueness."""
import sys
from collections import Counter
from pathlib import Path
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit

ROOT = Path(__file__).parent.parent.parent.parent


def _build_app(tmp_path: Path, *, auth_enabled: bool = False, keypair=None):
    from api import build_app
    from auth import AuthConfig
    from scenarios import ScenarioManager
    from state import AppState
    from stream import StreamManager

    state = AppState()
    streams = StreamManager(state, static_dir=tmp_path / "streams")
    scenarios = ScenarioManager(tmp_path / "scenarios.json", state)
    mesh_ca = SimpleNamespace(controller_keypair=keypair) if keypair else None
    app = build_app(
        state,
        scenarios,
        streams=streams,
        auth_config=AuthConfig(enabled=auth_enabled),
        mesh_ca=mesh_ca,
    )
    return app


def _token(keypair, scopes):
    from auth import create_jwt

    return create_jwt(keypair, scopes, subject="user-1")


def _headers(token):
    return {"Authorization": f"Bearer {token}"}


@pytest.fixture
def keypair():
    from transport import IdentityKeyPair

    return IdentityKeyPair.generate()


class TestRouterScopeGuard:
    def test_endpoint_layout_profile_read_requires_read_scope(self, tmp_path, keypair):
        from fastapi.testclient import TestClient

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        response = client.get(
            "/api/v1/audio/endpoints/layout-profiles?node_id=missing-node",
            headers=_headers(_token(keypair, ["write"])),
        )
        assert response.status_code == 403
        assert response.json()["detail"]["code"] == "insufficient_scope"

    def test_endpoint_layout_profile_write_requires_write_scope(self, tmp_path, keypair):
        from fastapi.testclient import TestClient

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        response = client.post(
            "/api/v1/audio/endpoints/layout-profiles",
            json={"node_id": "missing-node", "endpoint_id": "windows.wasapi:device"},
            headers=_headers(_token(keypair, ["read"])),
        )
        assert response.status_code == 403
        assert response.json()["detail"]["code"] == "insufficient_scope"

    def test_media_artwork_read_post_accepts_read_scope(self, tmp_path, keypair):
        from fastapi.testclient import TestClient

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        response = client.post(
            "/api/v1/audio/media/artwork",
            json={"node_id": "missing-node", "session_id": "windows.gstmtc:app:0"},
            headers=_headers(_token(keypair, ["read"])),
        )
        # The read-scope guard passed; node resolution rejects the request.
        assert response.status_code == 404

    def test_media_artwork_read_post_rejects_write_only_scope(self, tmp_path, keypair):
        from fastapi.testclient import TestClient

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        response = client.post(
            "/api/v1/audio/media/artwork",
            json={"node_id": "missing-node", "session_id": "windows.gstmtc:app:0"},
            headers=_headers(_token(keypair, ["write"])),
        )
        assert response.status_code == 403
        assert response.json()["detail"]["code"] == "insufficient_scope"

    def test_read_can_get_previously_unchecked_router(self, tmp_path, keypair):
        from fastapi.testclient import TestClient

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        response = client.get(
            "/api/v1/cloud-drive/drives",
            headers=_headers(_token(keypair, ["read"])),
        )
        assert response.status_code == 200

    def test_read_cannot_post_or_delete_on_previously_unchecked_router(
        self, tmp_path, keypair
    ):
        from fastapi.testclient import TestClient

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        headers = _headers(_token(keypair, ["read"]))
        body = {
            "drive_id": "drive-1",
            "kind": "local",
            "local_path": str(tmp_path / "drive"),
        }

        post = client.post("/api/v1/cloud-drive/drives", json=body, headers=headers)
        delete = client.delete("/api/v1/cloud-drive/drives/drive-1", headers=headers)

        for response in (post, delete):
            assert response.status_code == 403
            assert response.json()["detail"]["code"] == "insufficient_scope"

    def test_write_can_post(self, tmp_path, keypair):
        from fastapi.testclient import TestClient

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        response = client.post(
            "/api/v1/cloud-drive/drives",
            json={
                "drive_id": "drive-1",
                "kind": "local",
                "local_path": str(tmp_path / "drive"),
            },
            headers=_headers(_token(keypair, ["write"])),
        )
        assert response.status_code not in (401, 403)

    def test_admin_required_paths_reject_write_only(self, tmp_path, keypair):
        from fastapi.testclient import TestClient

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        headers = _headers(_token(keypair, ["write"]))

        users = client.get("/api/v1/users", headers=headers)
        wg_peer = client.post(
            "/api/v1/wg/peer",
            json={
                "controller_id": "peer",
                "public_key": "key",
                "endpoint": "10.0.0.1:51820",
            },
            headers=headers,
        )

        for response in (users, wg_peer):
            assert response.status_code == 403
            assert response.json()["detail"]["code"] == "insufficient_scope"

    def test_admin_token_passes_admin_guard(self, tmp_path, keypair):
        from fastapi.testclient import TestClient

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        response = client.post(
            "/api/v1/wg/peer",
            json={
                "controller_id": "peer",
                "public_key": "key",
                "endpoint": "10.0.0.1:51820",
            },
            headers=_headers(_token(keypair, ["admin"])),
        )
        # Guard passed; WG peering itself is not configured in this app.
        assert response.status_code == 503

    def test_unauthenticated_request_is_rejected(self, tmp_path, keypair):
        from fastapi.testclient import TestClient

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        response = client.get("/api/v1/cloud-drive/drives")
        assert response.status_code == 401


class TestInputWebSocketAuth:
    def test_unauthenticated_rejected(self, tmp_path, keypair):
        from fastapi.testclient import TestClient
        from starlette.websockets import WebSocketDisconnect

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        with pytest.raises(WebSocketDisconnect) as exc:
            with client.websocket_connect("/api/v1/input/node-1/ws"):
                pass
        assert exc.value.code == 4001

    def test_read_only_token_rejected(self, tmp_path, keypair):
        from fastapi.testclient import TestClient
        from starlette.websockets import WebSocketDisconnect

        client = TestClient(_build_app(tmp_path, auth_enabled=True, keypair=keypair))
        token = _token(keypair, ["read"])
        with pytest.raises(WebSocketDisconnect) as exc:
            with client.websocket_connect(
                f"/api/v1/input/node-1/ws?token={token}"
            ) as ws:
                ws.receive_json()
        assert exc.value.code == 4003


class TestGraphQLFlag:
    def test_disabled_has_no_routes_and_returns_404(self, tmp_path, monkeypatch):
        from fastapi.testclient import TestClient

        monkeypatch.delenv("OZMA_GRAPHQL", raising=False)
        app = _build_app(tmp_path)
        assert not any(
            getattr(route, "path", "") in ("/graphql", "/graphiql")
            for route in app.routes
        )
        client = TestClient(app)
        assert client.get("/graphiql").status_code == 404
        assert client.post("/graphql", json={"query": "{ __typename }"}).status_code == 404

    def test_enabled_builds_app_and_serves_graphql(self, tmp_path, monkeypatch):
        import pytest
        from fastapi.testclient import TestClient

        pytest.importorskip("strawberry")
        monkeypatch.setenv("OZMA_GRAPHQL", "1")
        app = _build_app(tmp_path)
        paths = {getattr(route, "path", "") for route in app.routes}
        assert "/graphql" in paths
        assert "/graphiql" in paths

        client = TestClient(app)
        response = client.post("/graphql", json={"query": "{ __typename }"})
        assert response.status_code == 200
        assert response.json()["data"]["__typename"] == "Query"
        assert client.get("/graphiql").status_code == 200

    def test_enabled_with_auth_requires_token(self, tmp_path, keypair, monkeypatch):
        import pytest
        from fastapi.testclient import TestClient

        pytest.importorskip("strawberry")
        monkeypatch.setenv("OZMA_GRAPHQL", "1")
        app = _build_app(tmp_path, auth_enabled=True, keypair=keypair)
        client = TestClient(app)

        assert client.post(
            "/graphql", json={"query": "{ __typename }"}
        ).status_code == 401

        response = client.post(
            "/graphql",
            json={"query": "{ __typename }"},
            headers=_headers(_token(keypair, ["write"])),
        )
        assert response.status_code == 200
        assert response.json()["data"]["__typename"] == "Query"

    def test_only_one_create_router_and_no_shadow_or_orphan(self):
        assert not (ROOT / "controller" / "gql_router.py").exists()
        assert not (ROOT / "controller" / "graphql_api").exists()
        source = (ROOT / "controller" / "graphql_api.py").read_text()
        assert source.count("def create_router(") == 1


class TestRouteUniqueness:
    def test_no_duplicate_method_path_routes(self, tmp_path, monkeypatch):
        monkeypatch.delenv("OZMA_GRAPHQL", raising=False)
        app = _build_app(tmp_path)
        seen: Counter[tuple[str, str]] = Counter()
        duplicates: list[tuple[str, str]] = []
        for route in app.routes:
            path = getattr(route, "path", None)
            methods = getattr(route, "methods", None) or ()
            if not path:
                continue
            for method in methods:
                seen[(method, path)] += 1
                if seen[(method, path)] > 1:
                    duplicates.append((method, path))
        assert duplicates == []
