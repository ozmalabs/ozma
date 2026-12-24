from __future__ import annotations

import pytest

from controller.auth import AuthContext
from controller.media_catalog_runtime import catalog_user_is_bound
from controller.media_discovery_config import (
    DiscoveryConfigError,
    SEERR_API_KEY_ENV,
    SEERR_ORIGIN_ENV,
    SEERR_USER_ID_ENV,
    configured_discovery,
    configured_seerr_discovery,
    viewer_is_bound,
)


MEDIA_ENV_NAMES = (
    SEERR_ORIGIN_ENV,
    SEERR_USER_ID_ENV,
    SEERR_API_KEY_ENV,
    "OZMA_SEERR_API_KEY",
    "OZMA_VOICE_CONFIG_PATH",
    "OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID",
    "OZMA_MEDIA_INDEX_PATH",
    "OZMA_MEDIA_PRINCIPAL_SCOPE",
    "OZMA_MEDIA_PRINCIPAL_USER_ID",
    "OZMA_JELLYFIN_URL",
    "OZMA_JELLYFIN_API_KEY",
    "OZMA_JELLYFIN_USER_ID",
    "OZMA_MEDIA_SOURCE_ROOTS",
)


def _clear_media_env(monkeypatch):
    for name in MEDIA_ENV_NAMES:
        monkeypatch.delenv(name, raising=False)


def test_configured_discovery_is_absent_only_when_every_media_setting_is_unset():
    assert configured_discovery({}) is None
    assert configured_discovery({
        SEERR_ORIGIN_ENV: "  ",
        SEERR_USER_ID_ENV: "",
        SEERR_API_KEY_ENV: "",
    }) is None
    assert configured_seerr_discovery({}) is None


def test_configured_discovery_validates_and_redacts_explicit_settings():
    config = configured_discovery({
        SEERR_ORIGIN_ENV: " https://seerr.example.test:5055/ ",
        SEERR_USER_ID_ENV: " 7 ",
        SEERR_API_KEY_ENV: " media-secret-key ",
    })
    assert config is not None
    assert config.origin == "https://seerr.example.test:5055"
    assert config.user_id == 7
    assert config.api_key == "media-secret-key"
    assert "media-secret-key" not in repr(config)
    assert "media-secret-key" not in str(config)


@pytest.mark.parametrize("missing", [
    SEERR_ORIGIN_ENV, SEERR_USER_ID_ENV, SEERR_API_KEY_ENV,
])
def test_configured_discovery_rejects_partial_configuration(missing):
    values = {
        SEERR_ORIGIN_ENV: "http://127.0.0.1:5055",
        SEERR_USER_ID_ENV: "7",
        SEERR_API_KEY_ENV: "partial-secret",
    }
    del values[missing]
    with pytest.raises(DiscoveryConfigError) as caught:
        configured_discovery(values)
    message = str(caught.value)
    assert "origin, user ID, and API key together" in message
    assert "partial-secret" not in message
    assert "127.0.0.1" not in message


@pytest.mark.parametrize("origin", [
    "http://seerr.example.test:5055",
    "http://user:password@127.0.0.1:5055",
    "http://127.0.0.1:5055/api",
    "http://127.0.0.1:5055/?x=1",
    "http://127.0.0.1:5055/#fragment",
    "ftp://127.0.0.1:5055",
    "http://127.0.0.1:5055 with-space",
    "not-a-url",
])
def test_configured_discovery_rejects_unsafe_or_invalid_origin_without_echoing_it(origin):
    with pytest.raises(DiscoveryConfigError) as caught:
        configured_discovery({
            SEERR_ORIGIN_ENV: origin,
            SEERR_USER_ID_ENV: "7",
            SEERR_API_KEY_ENV: "secret-key",
        })
    message = str(caught.value)
    assert SEERR_ORIGIN_ENV in message
    assert "password" not in message
    assert origin not in message
    assert "secret-key" not in message


@pytest.mark.parametrize("user_id", [
    "0", "-1", "+7", "seven", "1.5", "9223372036854775808",
])
def test_configured_discovery_rejects_invalid_user_id_without_echoing_it(user_id):
    with pytest.raises(DiscoveryConfigError) as caught:
        configured_discovery({
            SEERR_ORIGIN_ENV: "http://127.0.0.1:5055",
            SEERR_USER_ID_ENV: user_id,
            SEERR_API_KEY_ENV: "secret-key",
        })
    message = str(caught.value)
    assert SEERR_USER_ID_ENV in message
    assert user_id not in message
    assert "secret-key" not in message


@pytest.mark.parametrize("api_key", [
    "secret with space", "secret\nnewline", "sécret", "secret\x7f",
])
def test_configured_discovery_rejects_invalid_api_key_without_echoing_it(api_key):
    with pytest.raises(DiscoveryConfigError) as caught:
        configured_discovery({
            SEERR_ORIGIN_ENV: "http://127.0.0.1:5055",
            SEERR_USER_ID_ENV: "7",
            SEERR_API_KEY_ENV: api_key,
        })
    message = str(caught.value)
    assert SEERR_API_KEY_ENV in message
    assert api_key.strip() not in message
    assert "secret" not in message


def test_viewer_binding_requires_matching_named_jwt_principal():
    bound = AuthContext(
        authenticated=True, scopes=["read"], source_ip="127.0.0.1",
        auth_method="jwt", user_id="alice",
    )
    assert viewer_is_bound(bound, "alice") is True
    assert viewer_is_bound(bound, "bob") is False
    assert viewer_is_bound(bound, None) is False
    assert viewer_is_bound(bound, "") is False
    assert viewer_is_bound(
        AuthContext(
            authenticated=True, scopes=["read"], source_ip="127.0.0.1",
            auth_method="wireguard", user_id="alice",
        ),
        "alice",
    ) is False
    assert viewer_is_bound(
        AuthContext(authenticated=False, scopes=["read"], source_ip="127.0.0.1",
                    auth_method="none"),
        "alice",
    ) is False
    # Same semantics as the catalog binding used by the other media routes.
    assert viewer_is_bound(bound, "alice") == catalog_user_is_bound(bound, "alice")
    assert viewer_is_bound(bound, "bob") == catalog_user_is_bound(bound, "bob")


def _build_app(tmp_path):
    from api import build_app
    from auth import AuthConfig
    from scenarios import ScenarioManager
    from state import AppState
    from transport import IdentityKeyPair
    from controller.media_index import MediaIndex

    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
    )
    from auth import create_jwt

    tokens = {
        "alice": create_jwt(keypair, ["read", "write"], subject="alice"),
        "bob": create_jwt(keypair, ["read", "write"], subject="bob"),
    }
    return app, tokens, MediaIndex(tmp_path / "index.sqlite")


def _set_explicit_env(monkeypatch):
    monkeypatch.setenv(SEERR_ORIGIN_ENV, "http://127.0.0.1:5055/")
    monkeypatch.setenv(SEERR_USER_ID_ENV, "7")
    monkeypatch.setenv(SEERR_API_KEY_ENV, "media-seerr-secret")


def test_seerr_discovery_uses_explicit_media_settings_bound_to_catalog_principal(
    tmp_path, monkeypatch,
):
    from fastapi.testclient import TestClient
    from controller.voice_seerr import Movie, Seerr

    _clear_media_env(monkeypatch)
    _set_explicit_env(monkeypatch)
    # A stale voice key must not replace the explicit media-owned key.
    monkeypatch.setenv("OZMA_SEERR_API_KEY", "voice-seerr-key")
    app, tokens, index = _build_app(tmp_path)
    app.state.media_catalog_runtime = (index, object(), "viewer:alice", "alice")
    calls = []

    async def find(self, query):
        calls.append((self.origin, self.user_id, self.headers["X-Api-Key"], query))
        return [Movie(329865, "Arrival", "2016")]

    monkeypatch.setattr(Seerr, "find", find)
    with TestClient(app) as client:
        response = client.get(
            "/api/v1/media/discovery/seerr?q=Arrival",
            headers={"Authorization": f"Bearer {tokens['alice']}"},
        )
    assert response.status_code == 200
    assert response.json()["catalog_projection"] == "joined"
    assert response.json()["items"][0]["work_id"] == "movie:tmdb:329865"
    assert calls == [
        ("http://127.0.0.1:5055", 7, "media-seerr-secret", "Arrival"),
    ]
    assert "media-seerr-secret" not in response.text


def test_seerr_discovery_rejects_wrong_viewer_before_provider_call(tmp_path, monkeypatch):
    from fastapi.testclient import TestClient
    from controller.voice_seerr import Seerr

    _clear_media_env(monkeypatch)
    _set_explicit_env(monkeypatch)
    app, tokens, index = _build_app(tmp_path)
    app.state.media_catalog_runtime = (index, object(), "viewer:alice", "alice")
    calls = []

    async def find(self, query):
        calls.append(query)
        return []

    monkeypatch.setattr(Seerr, "find", find)
    with TestClient(app) as client:
        response = client.get(
            "/api/v1/media/discovery/seerr?q=Arrival",
            headers={"Authorization": f"Bearer {tokens['bob']}"},
        )
    assert response.status_code == 403
    assert calls == []
    assert "media-seerr-secret" not in response.text


def test_seerr_discovery_rejects_partial_media_settings_without_voice_fallback(
    tmp_path, monkeypatch,
):
    from fastapi.testclient import TestClient
    from controller.voice_seerr import Seerr
    from controller.voice_terminal import VoiceConfig

    _clear_media_env(monkeypatch)
    monkeypatch.setenv(SEERR_ORIGIN_ENV, "http://127.0.0.1:5055")
    monkeypatch.setenv(SEERR_API_KEY_ENV, "partial-secret")
    monkeypatch.setenv("OZMA_SEERR_API_KEY", "voice-seerr-key")
    app, tokens, index = _build_app(tmp_path)
    voice_config = VoiceConfig.model_validate({
        "nemo_origin": "http://127.0.0.1:18030",
        "pending_movies": str(tmp_path / "watches.sqlite"),
        "seerr": {"origin": "http://127.0.0.1:5055", "user_id": 7},
        "jellyfin": {
            "origin": "http://127.0.0.1:8096", "user_id": "jf-7",
            "display_socket": str(tmp_path / "mpv.sock"),
        },
    })
    app.state.movie_watch_runtime = (voice_config, "alice")
    calls = []

    async def find(self, query):
        calls.append(query)
        return []

    monkeypatch.setattr(Seerr, "find", find)
    with TestClient(app) as client:
        response = client.get(
            "/api/v1/media/discovery/seerr?q=Arrival",
            headers={"Authorization": f"Bearer {tokens['alice']}"},
        )
    assert response.status_code == 503
    assert response.json() == {"detail": "Seerr discovery is not configured"}
    assert calls == []
    assert "partial-secret" not in response.text
    assert "voice-seerr-key" not in response.text


def test_seerr_discovery_rejects_invalid_media_settings_without_leaking_secret(
    tmp_path, monkeypatch,
):
    from fastapi.testclient import TestClient
    from controller.voice_seerr import Seerr

    _clear_media_env(monkeypatch)
    monkeypatch.setenv(SEERR_ORIGIN_ENV, "http://seerr.example.test:5055")
    monkeypatch.setenv(SEERR_USER_ID_ENV, "7")
    monkeypatch.setenv(SEERR_API_KEY_ENV, "leaky-secret")
    app, tokens, index = _build_app(tmp_path)
    app.state.media_catalog_runtime = (index, object(), "viewer:alice", "alice")
    calls = []

    async def find(self, query):
        calls.append(query)
        return []

    monkeypatch.setattr(Seerr, "find", find)
    with TestClient(app) as client:
        response = client.get(
            "/api/v1/media/discovery/seerr?q=Arrival",
            headers={"Authorization": f"Bearer {tokens['alice']}"},
        )
    assert response.status_code == 503
    assert calls == []
    assert "leaky-secret" not in response.text
    assert "seerr.example.test" not in response.text


def test_seerr_discovery_explicit_media_settings_require_catalog_principal(
    tmp_path, monkeypatch,
):
    from fastapi.testclient import TestClient
    from controller.voice_seerr import Seerr

    _clear_media_env(monkeypatch)
    _set_explicit_env(monkeypatch)
    app, tokens, _index = _build_app(tmp_path)
    calls = []

    async def find(self, query):
        calls.append(query)
        return []

    monkeypatch.setattr(Seerr, "find", find)
    with TestClient(app) as client:
        response = client.get(
            "/api/v1/media/discovery/seerr?q=Arrival",
            headers={"Authorization": f"Bearer {tokens['alice']}"},
        )
    assert response.status_code == 503
    assert calls == []


def test_seerr_discovery_keeps_voice_only_behavior_when_media_settings_unset(
    tmp_path, monkeypatch,
):
    from fastapi.testclient import TestClient
    from controller.voice_seerr import Movie, Seerr
    from controller.voice_terminal import VoiceConfig

    _clear_media_env(monkeypatch)
    monkeypatch.setenv("OZMA_SEERR_API_KEY", "voice-seerr-key")
    app, tokens, _index = _build_app(tmp_path)
    voice_config = VoiceConfig.model_validate({
        "nemo_origin": "http://127.0.0.1:18030",
        "pending_movies": str(tmp_path / "watches.sqlite"),
        "seerr": {"origin": "http://127.0.0.1:5055", "user_id": 9},
        "jellyfin": {
            "origin": "http://127.0.0.1:8096", "user_id": "jf-9",
            "display_socket": str(tmp_path / "mpv.sock"),
        },
    })
    app.state.movie_watch_runtime = (voice_config, "alice")
    calls = []

    async def find(self, query):
        calls.append((self.origin, self.user_id, self.headers["X-Api-Key"], query))
        return [Movie(329865, "Arrival", "2016")]

    monkeypatch.setattr(Seerr, "find", find)
    with TestClient(app) as client:
        response = client.get(
            "/api/v1/media/discovery/seerr?q=Arrival",
            headers={"Authorization": f"Bearer {tokens['alice']}"},
        )
    assert response.status_code == 200
    assert response.json()["catalog_projection"] == "unconfigured"
    assert calls == [("http://127.0.0.1:5055", 9, "voice-seerr-key", "Arrival")]
