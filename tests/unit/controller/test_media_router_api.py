from __future__ import annotations

import sys
from pathlib import Path
from types import SimpleNamespace

import pytest
from fastapi.testclient import TestClient

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "controller"))


class FakeMediaRouter:
    def __init__(self):
        self.config = SimpleNamespace(enabled=True)
        self.search_calls = []
        self.unavailable_providers = []
        self.play_calls = []
        self.control_calls = []
        self.granted_control_calls = []
        self.granted_play_calls = []
        self.health_result = {
            "enabled": True,
            "kodi_enabled": True,
            "jellyfin_enabled": True,
            "kodi": {"ok": True, "url": "http://private-kodi", "error": "secret"},
            "jellyfin": {"ok": False, "url": "http://private-jellyfin", "error": "secret"},
        }
        self.play_result = {"ok": True, "item": {"evidence": {"selection": {"basis": "exact_title"}}}}
        self.control_result = {
            "ok": True, "status": "confirmed", "action": "pause",
            "evidence": {"level": "provider_readback", "provider": "kodi"},
        }

    async def health(self):
        return self.health_result

    async def search(self, query, *, kind, limit):
        self.search_calls.append((query, kind, limit))
        return [SimpleNamespace(to_dict=lambda: {
            "id": "provider-7", "title": "Example", "evidence": {
                "identity": {"provider": "jellyfin", "provider_item_id": "provider-7"},
            },
        })]

    async def search_with_status(self, query, *, kind, limit):
        items = await self.search(query, kind=kind, limit=limit)
        return items, self.unavailable_providers

    async def play(self, query, *, kind, target, mode):
        self.play_calls.append((query, kind, target, mode))
        return self.play_result

    async def control(self, action, *, target, position_seconds, offer_id=None, expected_content_url=None):
        self.control_calls.append((action, target, position_seconds))
        if offer_id is not None:
            self.granted_control_calls.append((action, offer_id, expected_content_url))
        return self.control_result

    async def play_granted_content(self, content_url, ticket, offer_id, *, target):
        self.granted_play_calls.append((content_url, ticket, offer_id, target))
        return {"ok": True, "status": "playing", "evidence": {"offer_id": offer_id}}


@pytest.fixture
def api(tmp_path):
    from api import build_app
    from auth import AuthConfig, create_jwt
    from scenarios import ScenarioManager
    from state import AppState
    from stream import StreamManager
    from transport import IdentityKeyPair

    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        streams=StreamManager(state, static_dir=tmp_path / "streams"),
        auth_config=AuthConfig(enabled=True),
        mesh_ca=SimpleNamespace(controller_keypair=keypair),
    )
    router = FakeMediaRouter()
    app.state.media_router_runtime = (router, "user-1")
    app.state.test_jwt_keypair = keypair
    client = TestClient(app)

    def token(user_id="user-1", scopes=("read",)):
        return {"Authorization": "Bearer " + create_jwt(keypair, list(scopes), subject=user_id)}

    return client, router, token


def test_search_is_read_scoped_named_user_bound_and_returns_identity_evidence(api):
    client, router, token = api
    response = client.get(
        "/api/v1/media/search", params={"query": "Example"}, headers=token(),
    )
    assert response.status_code == 200
    assert response.json()["items"][0]["evidence"]["identity"]["provider_item_id"] == "provider-7"
    assert response.json()["complete"] is True
    assert response.json()["unavailable_providers"] == []
    assert router.search_calls == [("Example", "auto", 10)]

    assert client.get(
        "/api/v1/media/search?query=Example", headers=token(scopes=("write",)),
    ).status_code == 403
    assert client.get(
        "/api/v1/media/search?query=Example", headers=token("user-2"),
    ).status_code == 403


def test_search_preserves_available_results_when_a_provider_is_unavailable(api):
    client, router, token = api
    router.unavailable_providers = ["jellyfin"]
    response = client.get(
        "/api/v1/media/search", params={"query": "Example"}, headers=token(),
    )
    assert response.status_code == 200
    payload = response.json()
    assert payload["items"][0]["id"] == "provider-7"
    assert payload["complete"] is False
    assert payload["unavailable_providers"] == ["jellyfin"]


def test_play_requires_write_scope_and_reports_unknown_outcome_without_retry(api):
    client, router, token = api
    body = {"query": "Example", "kind": "movie", "target": "TV"}
    assert client.post("/api/v1/media/play", json=body, headers=token()).status_code == 403
    success = client.post(
        "/api/v1/media/play", json=body, headers=token(scopes=("write",)),
    )
    assert success.status_code == 200
    assert success.json()["item"]["evidence"]["selection"]["basis"] == "exact_title"
    assert router.play_calls == [("Example", "movie", "TV", "play")]

    from media_router import KodiCommandOutcomeUnknown
    async def unknown(*_args, **_kwargs):
        raise KodiCommandOutcomeUnknown("upstream detail must not escape")
    router.play = unknown
    response = client.post(
        "/api/v1/media/play", json=body, headers=token(scopes=("write",)),
    )
    assert response.status_code == 504
    assert response.json()["detail"]["code"] == "playback_outcome_unknown"
    assert "upstream detail" not in response.text


def test_health_is_admin_only_and_sanitizes_provider_details(api):
    client, _router, token = api
    assert client.get("/api/v1/media/health", headers=token()).status_code == 403
    response = client.get(
        "/api/v1/media/health", headers=token(scopes=("admin",)),
    )
    assert response.status_code == 200
    payload = response.json()
    assert payload["kodi"] == {"ok": True}
    assert payload["jellyfin"] == {"ok": False}
    assert "private-" not in response.text
    assert "secret" not in response.text


def test_media_control_is_write_scoped_bound_and_validates_seek(api):
    client, router, token = api
    body = {"action": "pause", "target": "lounge"}
    assert client.post("/api/v1/media/control", json=body, headers=token()).status_code == 403
    assert client.post(
        "/api/v1/media/control", json=body, headers=token("user-2", scopes=("write",)),
    ).status_code == 403
    response = client.post(
        "/api/v1/media/control", json=body, headers=token(scopes=("write",)),
    )
    assert response.status_code == 200
    assert response.json()["evidence"]["level"] == "provider_readback"
    assert router.control_calls == [("pause", "lounge", None)]

    assert client.post(
        "/api/v1/media/control", json={"action": "seek"}, headers=token(scopes=("write",)),
    ).status_code == 422
    assert client.post(
        "/api/v1/media/control",
        json={"action": "seek", "position_seconds": True},
        headers=token(scopes=("write",)),
    ).status_code == 422
    assert client.post(
        "/api/v1/media/control",
        json={"action": "pause", "position_seconds": 10},
        headers=token(scopes=("write",)),
    ).status_code == 422
    assert client.post(
        "/api/v1/media/control", json={"action": "toggle"}, headers=token(scopes=("write",)),
    ).status_code == 422


def test_media_control_sanitizes_conflict_and_unknown_outcomes(api):
    client, router, token = api
    router.control_result = {"ok": False, "status": "ambiguous_active_video"}
    conflict = client.post(
        "/api/v1/media/control", json={"action": "stop"}, headers=token(scopes=("write",)),
    )
    assert conflict.status_code == 409
    assert conflict.json()["detail"]["code"] == "ambiguous_active_video"

    from media_router import KodiCommandOutcomeUnknown
    async def unknown(*_args, **_kwargs):
        raise KodiCommandOutcomeUnknown("private Kodi detail")
    router.control = unknown
    response = client.post(
        "/api/v1/media/control", json={"action": "seek", "position_seconds": 15},
        headers=token(scopes=("write",)),
    )
    assert response.status_code == 504
    assert response.json()["detail"]["code"] == "receiver_command_outcome_unknown"
    assert "private Kodi detail" not in response.text


def test_media_control_revalidates_bound_offer_before_controlling_granted_stream(api):
    client, router, token = api

    class FakeIndex:
        def authorize_delivery_offer(self, principal_scope, offer_id):
            assert principal_scope == "user:user-1"
            if offer_id != "ready-offer":
                return None
            return (SimpleNamespace(offer_id=offer_id), object())

    router.config.receiver_content_origin = "https://controller.lan"
    client.app.state.media_catalog_runtime = (
        FakeIndex(), object(), "user:user-1", "user-1",
    )
    denied = client.post(
        "/api/v1/media/control",
        json={"action": "pause", "offer_id": "ready-offer"},
        headers=token("user-2", scopes=("write",)),
    )
    assert denied.status_code == 403
    missing = client.post(
        "/api/v1/media/control",
        json={"action": "pause", "offer_id": "missing"},
        headers=token(scopes=("write",)),
    )
    assert missing.status_code == 404
    response = client.post(
        "/api/v1/media/control",
        json={"action": "pause", "offer_id": "ready-offer"},
        headers=token(scopes=("write",)),
    )
    assert response.status_code == 200
    assert router.granted_control_calls == [(
        "pause", "ready-offer",
        "https://controller.lan/api/v1/media/offers/ready-offer/content",
    )]


def test_media_control_with_offer_id_requires_a_current_grant(api):
    client, router, token = api
    router.config.receiver_content_origin = "https://controller.lan"
    response = client.post(
        "/api/v1/media/control",
        json={"action": "stop", "offer_id": "unconfigured"},
        headers=token(scopes=("write",)),
    )
    assert response.status_code == 503
    assert router.control_calls == []


def test_play_rejects_unbound_provider_profile_and_unsupported_mode(api):
    client, _router, token = api
    write = token(scopes=("write",))
    assert client.post(
        "/api/v1/media/play", json={"query": "X", "profile": "other-user"}, headers=write,
    ).status_code == 422
    assert client.post(
        "/api/v1/media/play", json={"query": "X", "mode": "shuffle"}, headers=write,
    ).status_code == 422


def test_search_is_unavailable_when_no_media_provider_is_configured(api):
    client, router, token = api
    router.config.enabled = False
    response = client.get("/api/v1/media/search?query=Example", headers=token())
    assert response.status_code == 503
    denied = client.get(
        "/api/v1/media/search?query=Example", headers=token("user-2"),
    )
    assert denied.status_code == 403


def test_search_marks_partial_provider_failure_without_exposing_error(api):
    client, router, token = api
    router.unavailable_providers = ["jellyfin"]
    response = client.get("/api/v1/media/search?query=Example", headers=token())
    assert response.status_code == 200
    assert response.json()["complete"] is False
    assert response.json()["unavailable_providers"] == ["jellyfin"]
    assert response.json()["items"]
    assert "private" not in response.text


def test_granted_offer_play_requires_viewer_binding_and_ready_offer(api):
    client, router, token = api

    class FakeIndex:
        def _authorized(self, principal_scope, offer_id):
            assert principal_scope == "user:user-1"
            if offer_id != "ready-offer":
                return None
            offer = SimpleNamespace(
                offer_id=offer_id,
                principal_scope=principal_scope,
                source_revision="revision:ready",
            )
            grant = SimpleNamespace(
                grant_id="grant:ready",
                offer_id=offer_id,
                principal_scope=principal_scope,
            )
            return offer, grant

        def authorize_delivery_offer(self, principal_scope, offer_id):
            return self._authorized(principal_scope, offer_id)

        def offer_grant_is_active(
            self, principal_scope, offer_id, grant_id, *, expected_offer,
        ):
            authorized = self._authorized(principal_scope, offer_id)
            return bool(
                authorized is not None
                and authorized[0] == expected_offer
                and authorized[1].grant_id == grant_id
            )

    router.config.receiver_content_origin = "https://controller.lan"
    client.app.state.media_catalog_runtime = (
        FakeIndex(), object(), "user:user-1", "user-1",
    )
    unauthorized = client.post(
        "/api/v1/media/offers/ready-offer/play", json={}, headers=token(),
    )
    assert unauthorized.status_code == 403
    missing = client.post(
        "/api/v1/media/offers/missing/play", json={}, headers=token(scopes=("write",)),
    )
    assert missing.status_code == 404
    response = client.post(
        "/api/v1/media/offers/ready-offer/play", json={}, headers=token(scopes=("write",)),
    )
    assert response.status_code == 200
    assert response.json()["status"] == "playing"
    content_url, ticket, offer_id, target = router.granted_play_calls[0]
    assert content_url == "https://controller.lan/api/v1/media/offers/ready-offer/content"
    assert ticket and offer_id == "ready-offer" and target is None
    from auth import verify_jwt
    claims = verify_jwt(
        ticket, client.app.state.test_jwt_keypair.public_key,
        expected_audience="ozma-media-content",
    )
    assert claims["sub"] == "user-1"
    assert claims["scopes"] == ["read"]
    assert claims["offer_id"] == "ready-offer"
    assert claims["grant_id"] == "grant:ready"
    assert claims["source_revision"] == "revision:ready"
    assert claims["principal_scope"] == "user:user-1"


def test_granted_offer_play_requires_explicit_receiver_reachable_origin(api):
    client, router, token = api

    class FakeIndex:
        def _authorized(self, principal_scope, offer_id):
            offer = SimpleNamespace(
                offer_id=offer_id,
                principal_scope=principal_scope,
                source_revision="revision:ready",
            )
            grant = SimpleNamespace(
                grant_id="grant:ready",
                offer_id=offer_id,
                principal_scope=principal_scope,
            )
            return offer, grant

        def authorize_delivery_offer(self, principal_scope, offer_id):
            return self._authorized(principal_scope, offer_id)

        def offer_grant_is_active(
            self, principal_scope, offer_id, grant_id, *, expected_offer,
        ):
            authorized = self._authorized(principal_scope, offer_id)
            return bool(
                authorized is not None
                and authorized[0] == expected_offer
                and authorized[1].grant_id == grant_id
            )

    client.app.state.media_catalog_runtime = (
        FakeIndex(), object(), "user:user-1", "user-1",
    )
    response = client.post(
        "/api/v1/media/offers/ready-offer/play", json={}, headers=token(scopes=("write",)),
    )
    assert response.status_code == 503
    assert router.granted_play_calls == []
