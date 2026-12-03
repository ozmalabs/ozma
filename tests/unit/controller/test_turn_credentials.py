# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Controller-issued TURN credentials (RFC 8489 long-term, coturn secret)."""

from __future__ import annotations

import base64
import hashlib
import hmac
import logging

import pytest

from config import Config
from turn_credentials import (
    TurnCredentialError,
    TurnCredentialIssuer,
    credential_for,
    parse_turn_servers,
    verify_credential,
)

pytestmark = pytest.mark.unit

SECRET = "controller-turn-secret"
NOW = 1_700_000_000


def _issuer(ttl: int = 3600) -> TurnCredentialIssuer:
    return TurnCredentialIssuer(
        "turn:relay.example:3478?transport=udp,turns:relay.example:5349", SECRET, ttl
    )


def _client(tmp_path, issuer=None, *, auth_enabled=False):
    from fastapi.testclient import TestClient
    from api import build_app
    from auth import AuthConfig
    from scenarios import ScenarioManager
    from state import AppState

    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=auth_enabled),
        turn_issuer=issuer,
    )
    return TestClient(app)


def _payload(**overrides) -> dict:
    payload = {
        "id": "node-a._ozma._udp.local.",
        "host": "10.0.0.10",
        "port": 7331,
    }
    payload.update(overrides)
    return payload


def test_credential_format_is_the_coturn_hmac_convention():
    issued = _issuer(300).issue("session-a", now=NOW)

    assert issued["servers"] == [
        "turn:relay.example:3478?transport=udp",
        "turns:relay.example:5349",
    ]
    assert issued["expires_at"] == NOW + 300
    assert issued["username"] == f"{NOW + 300}:session-a"
    expected = base64.b64encode(
        hmac.new(SECRET.encode(), issued["username"].encode(), hashlib.sha1).digest()
    ).decode()
    assert issued["credential"] == expected
    assert verify_credential(SECRET, issued["username"], issued["credential"])


def test_credentials_expire_and_are_scoped_by_username():
    issuer = _issuer(300)
    issued = issuer.issue("node-a", now=NOW)

    assert issuer.verify(issued["username"], issued["credential"], now=NOW + 299)
    assert not issuer.verify(issued["username"], issued["credential"], now=NOW + 300)
    # The expiry is embedded in the username, not only in the response field.
    assert issued["username"].startswith(f"{issued['expires_at']}:")


def test_wrong_secret_is_rejected_constant_time():
    issued = _issuer().issue("node-a", now=NOW)
    assert not verify_credential("wrong-secret", issued["username"], issued["credential"])
    assert not TurnCredentialIssuer(
        "turn:relay.example:3478", "wrong-secret"
    ).verify(issued["username"], issued["credential"], now=NOW)
    assert not verify_credential(SECRET, issued["username"], "not-the-credential")


def test_absent_and_partial_secret_configuration_is_a_typed_error():
    with pytest.raises(TurnCredentialError) as error:
        TurnCredentialIssuer("turn:relay.example:3478", "")
    assert error.value.code == "turn_secret_missing"

    with pytest.raises(TurnCredentialError) as error:
        TurnCredentialIssuer.from_settings("turn:relay.example:3478", "")
    assert error.value.code == "turn_secret_missing"

    assert TurnCredentialIssuer.from_settings("", "") is None


@pytest.mark.parametrize("ttl", [0, -1, 86_401])
def test_ttl_outside_the_short_lived_window_is_rejected(ttl):
    with pytest.raises(TurnCredentialError) as error:
        TurnCredentialIssuer("turn:relay.example:3478", SECRET, ttl)
    assert error.value.code == "turn_ttl_invalid"


def test_server_list_accepts_the_documented_forms_and_rejects_typos():
    assert parse_turn_servers(
        " turn:relay.example:3478?transport=udp , turns:[2001:db8::1]:5349 "
    ) == [
        "turn:relay.example:3478?transport=udp",
        "turns:[2001:db8::1]:5349",
    ]
    for value in [
        "https://relay.example",
        "turn:",
        "turn:relay.example?transport=sctp",
        "turn:user:pass@relay.example:3478",
        "turn:relay.example:not-a-port",
    ]:
        with pytest.raises(TurnCredentialError) as error:
            parse_turn_servers(value)
        assert error.value.code == "turn_server_invalid"


def test_config_reads_turn_settings_and_defaults(monkeypatch):
    monkeypatch.setenv("OZMA_TURN_SERVERS", "turn:relay.example:3478?transport=udp")
    monkeypatch.setenv("OZMA_TURN_SECRET", SECRET)
    monkeypatch.setenv("OZMA_TURN_TTL_SECONDS", "900")
    config = Config.from_env()
    assert config.turn_servers == "turn:relay.example:3478?transport=udp"
    assert config.turn_secret == SECRET
    assert config.turn_ttl_seconds == 900

    monkeypatch.delenv("OZMA_TURN_SERVERS", raising=False)
    monkeypatch.delenv("OZMA_TURN_SECRET", raising=False)
    monkeypatch.delenv("OZMA_TURN_TTL_SECONDS", raising=False)
    defaults = Config.from_env()
    assert defaults.turn_servers == ""
    assert defaults.turn_secret == ""
    assert defaults.turn_ttl_seconds == 3600


def test_secret_is_never_in_repr_logs_or_issued_data(caplog):
    caplog.set_level(logging.DEBUG)
    issuer = _issuer()
    assert SECRET not in repr(issuer)
    assert "<redacted>" in repr(issuer)

    issued = issuer.issue("node-a", now=NOW)
    assert SECRET not in repr(issued)
    with caplog.at_level(logging.DEBUG):
        issuer.issue("node-a", now=NOW)
    assert SECRET not in caplog.text


def test_credentials_endpoint_returns_an_ephemeral_set(tmp_path):
    client = _client(tmp_path, _issuer(600))
    response = client.get("/api/v1/turn/credentials", params={"node_id": "node-a"})

    assert response.status_code == 200
    body = response.json()
    assert set(body) == {"servers", "username", "credential", "expires_at"}
    assert body["username"].endswith(":node-a")
    assert body["servers"][0].startswith("turn:")
    assert SECRET not in response.text
    assert verify_credential(SECRET, body["username"], body["credential"])


def test_credentials_endpoint_uses_the_authenticated_node_as_subject(
    tmp_path, monkeypatch
):
    import api as controller_api
    from types import SimpleNamespace

    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "reader", "scopes": ["read"]} if token == "read-token" else None
        ),
    )
    app = _auth_app(
        tmp_path,
        SimpleNamespace(
            controller_keypair=SimpleNamespace(public_key=b"test-public-key")
        ),
    )
    from fastapi.testclient import TestClient

    client = TestClient(app)
    assert client.get("/api/v1/turn/credentials").status_code == 401
    response = client.get(
        "/api/v1/turn/credentials",
        headers={"Authorization": "Bearer node-token"},
    )
    assert response.status_code == 200
    assert response.json()["username"].endswith(":node-a")
    # A dashboard JWT is not a node identity and must not mint relay credentials.
    assert client.get(
        "/api/v1/turn/credentials",
        headers={"Authorization": "Bearer read-token"},
    ).status_code == 401


def test_credentials_endpoint_is_typed_when_not_configured(tmp_path):
    client = _client(tmp_path, None)
    response = client.get("/api/v1/turn/credentials", params={"node_id": "node-a"})
    assert response.status_code == 503
    assert response.json()["detail"]["code"] == "turn_not_configured"

    both = client.get(
        "/api/v1/turn/credentials",
        params={"node_id": "node-a", "session_id": "session-a"},
    )
    assert both.status_code == 400
    assert both.json()["detail"]["code"] == "turn_subject_invalid"


def test_credentials_endpoint_requires_a_node_token(tmp_path, monkeypatch):
    import api as controller_api

    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "admin", "scopes": ["admin", "write", "read"]}
            if token == "admin-token"
            else None
        ),
    )
    from types import SimpleNamespace

    app = _auth_app(tmp_path, SimpleNamespace(
        controller_keypair=SimpleNamespace(public_key=b"test-public-key")
    ))
    from fastapi.testclient import TestClient

    client = TestClient(app)
    assert client.get(
        "/api/v1/turn/credentials?node_id=node-a",
        headers={"Authorization": "Bearer node-token"},
    ).status_code == 200
    # Even an admin JWT is rejected: relay credentials are issued to nodes.
    assert client.get(
        "/api/v1/turn/credentials?node_id=node-a",
        headers={"Authorization": "Bearer admin-token"},
    ).status_code == 401


def _auth_app(tmp_path, mesh_ca):
    from api import build_app
    from auth import AuthConfig
    from scenarios import ScenarioManager
    from state import AppState

    state = AppState(node_token_store_path=tmp_path / "node_tokens.json")
    state.set_node_token("node-a", "node-token", source="enrollment")
    return build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True),
        mesh_ca=mesh_ca,
        turn_issuer=_issuer(),
    )


def test_registration_response_carries_turn_credentials_but_node_dict_does_not(tmp_path):
    from api import build_app
    from scenarios import ScenarioManager
    from state import AppState
    from fastapi.testclient import TestClient

    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        turn_issuer=_issuer(900),
    )
    client = TestClient(app)
    response = client.post("/api/v1/nodes/register", json=_payload())

    assert response.status_code == 200
    body = response.json()
    credentials = body["turn_credentials"]
    assert credentials["username"].endswith(":node-a._ozma._udp.local.")
    assert credentials["expires_at"] > 0
    assert verify_credential(
        SECRET, credentials["username"], credentials["credential"]
    )
    assert SECRET not in response.text
    assert "credential" not in body["node"]
    assert "turn_credentials" not in client.get("/api/v1/nodes").json()["nodes"][0]


def test_registration_without_turn_configuration_omits_the_field(tmp_path):
    client = _client(tmp_path, None)
    response = client.post("/api/v1/nodes/register", json=_payload())
    assert response.status_code == 200
    assert "turn_credentials" not in response.json()


def test_registration_logs_never_contain_the_secret(tmp_path, caplog):
    caplog.set_level(logging.DEBUG)
    client = _client(tmp_path, _issuer())
    response = client.post("/api/v1/nodes/register", json=_payload())
    assert response.status_code == 200
    assert SECRET not in caplog.text
