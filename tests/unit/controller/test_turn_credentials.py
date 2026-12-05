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
    PROFILE_HMAC_SHA1,
    PROFILE_HMAC_SHA256,
    TurnCredentialError,
    TurnCredentialIssuer,
    credential_for,
    parse_turn_servers,
    verify_credential,
)

pytestmark = pytest.mark.unit

SERVERS = "turn:relay.example:3478?transport=udp,turns:relay.example:5349"
SECRET = "controller-turn-secret-0123456789abcdef0123456789"
PREVIOUS_SECRET = "controller-turn-old-secret-fedcba9876543210fedcba"
NEW_SECRET = "controller-turn-new-secret-00112233445566778899"
WRONG_SECRET = "controller-turn-wrong-secret-aaaabbbbccccdddd"
NOW = 1_700_000_000


def _issuer(
    ttl: int = 3600,
    *,
    secret: str = SECRET,
    previous_secret: str = "",
    realm: str = "ozma",
    profile: str = PROFILE_HMAC_SHA1,
) -> TurnCredentialIssuer:
    return TurnCredentialIssuer(
        SERVERS,
        secret,
        ttl,
        previous_secret=previous_secret,
        realm=realm,
        profile=profile,
    )


def _verify(issuer, issued, *, subject="node-a", realm="ozma", now=NOW + 1, **kwargs):
    return issuer.verify(
        issued["username"],
        issued["credential"],
        subject=subject,
        realm=realm,
        now=now,
        **kwargs,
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


def test_credential_format_binds_realm_and_subject():
    issued = _issuer(300).issue("session-a", now=NOW)

    assert issued["servers"] == [
        "turn:relay.example:3478?transport=udp",
        "turns:relay.example:5349",
    ]
    assert issued["expires_at"] == NOW + 300
    assert issued["username"] == f"{NOW + 300}:session-a:ozma"
    expected = base64.b64encode(
        hmac.new(SECRET.encode(), issued["username"].encode(), hashlib.sha1).digest()
    ).decode()
    assert issued["credential"] == expected
    assert verify_credential(SECRET, issued["username"], issued["credential"])


def test_credentials_expire_and_are_scoped_by_username():
    issuer = _issuer(300)
    issued = issuer.issue("node-a", now=NOW)

    assert _verify(issuer, issued, now=NOW + 299)
    assert not _verify(issuer, issued, now=NOW + 300)
    # The expiry is embedded in the username, not only in the response field.
    assert issued["username"].startswith(f"{issued['expires_at']}:")


def test_wrong_secret_is_rejected_constant_time():
    issued = _issuer().issue("node-a", now=NOW)
    assert not verify_credential(WRONG_SECRET, issued["username"], issued["credential"])
    assert not _issuer(secret=WRONG_SECRET).verify(
        issued["username"],
        issued["credential"],
        subject="node-a",
        realm="ozma",
        now=NOW,
    )
    assert not verify_credential(SECRET, issued["username"], "not-the-credential")


def test_absent_partial_and_short_secret_configuration_is_typed():
    with pytest.raises(TurnCredentialError) as error:
        TurnCredentialIssuer("turn:relay.example:3478", "")
    assert error.value.code == "turn_secret_missing"

    with pytest.raises(TurnCredentialError) as error:
        TurnCredentialIssuer.from_settings("turn:relay.example:3478", "")
    assert error.value.code == "turn_secret_missing"

    assert TurnCredentialIssuer.from_settings("", "") is None

    with pytest.raises(TurnCredentialError) as error:
        TurnCredentialIssuer("turn:relay.example:3478", "short-secret")
    assert error.value.code == "turn_secret_weak"


@pytest.mark.parametrize(
    "secret",
    [
        "x" * 31,
        "a" * 32,
        "abcd" * 8,
        "password" * 4,
        "changeme" * 4,
    ],
)
def test_short_and_weak_secrets_are_rejected(secret):
    with pytest.raises(TurnCredentialError) as error:
        TurnCredentialIssuer("turn:relay.example:3478", secret)
    assert error.value.code == "turn_secret_weak"


def test_secret_file_replaces_the_inline_secret(tmp_path):
    secret_file = tmp_path / "turn-secret"
    secret_file.write_text(SECRET + "\n", encoding="utf-8")

    issuer = TurnCredentialIssuer.from_settings(
        SERVERS, secret_file=str(secret_file)
    )
    assert issuer is not None
    issued = issuer.issue("node-a", now=NOW)
    assert _verify(issuer, issued)

    with pytest.raises(TurnCredentialError) as error:
        TurnCredentialIssuer(SERVERS, SECRET, secret_file=str(secret_file))
    assert error.value.code == "turn_secret_ambiguous"

    with pytest.raises(TurnCredentialError) as error:
        TurnCredentialIssuer(SERVERS, secret_file=str(tmp_path / "missing"))
    assert error.value.code == "turn_secret_file_invalid"


def test_rotation_accepts_previous_and_issues_with_current():
    old = _issuer(secret=SECRET)
    old_issued = old.issue("node-a", now=NOW)

    rotated = _issuer(secret=NEW_SECRET, previous_secret=SECRET)
    assert rotated.rotation_enabled
    assert _verify(rotated, old_issued)
    assert not _issuer(secret=NEW_SECRET).verify(
        old_issued["username"],
        old_issued["credential"],
        subject="node-a",
        realm="ozma",
        now=NOW,
    )

    new_issued = rotated.issue("node-a", now=NOW)
    assert new_issued["credential"] == credential_for(
        NEW_SECRET, new_issued["username"]
    )
    assert new_issued["credential"] != credential_for(SECRET, new_issued["username"])
    assert _verify(rotated, new_issued)
    assert not _verify(old, new_issued)


def test_realm_and_subject_binding_is_checked_before_the_mac():
    issuer = _issuer(realm="relay.example")
    issued = issuer.issue("node-a", now=NOW)

    assert _verify(issuer, issued, realm="relay.example")
    assert not _verify(issuer, issued, subject="node-b", realm="relay.example")
    assert not _verify(issuer, issued, realm="other.example")
    assert not issuer.verify(
        issued["username"],
        issued["credential"],
        subject="node-b",
        realm="relay.example",
        now=NOW,
    )

    # Replacing the embedded realm without re-signing must fail the MAC.
    tampered = issued["username"].replace(":relay.example", ":evil.example")
    assert not issuer.verify(
        tampered,
        issued["credential"],
        subject="node-a",
        realm="evil.example",
        now=NOW,
    )


def test_mac_is_verified_before_expiry(monkeypatch):
    issuer = _issuer()
    expired = f"{NOW - 1}:node-a:ozma"

    def _expiry_must_not_be_read():
        raise AssertionError("expiry was evaluated before the MAC")

    monkeypatch.setattr("turn_credentials.time.time", _expiry_must_not_be_read)
    assert not issuer.verify(
        expired,
        "forged-credential",
        subject="node-a",
        realm="ozma",
    )

    # A valid MAC still expires; now= avoids the clock.
    assert not issuer.verify(
        expired,
        credential_for(SECRET, expired),
        subject="node-a",
        realm="ozma",
        now=NOW,
    )


def test_explicit_sha256_profile_is_opt_in():
    issuer = _issuer(profile=PROFILE_HMAC_SHA256)
    issued = issuer.issue("node-a", now=NOW)
    expected = base64.b64encode(
        hmac.new(SECRET.encode(), issued["username"].encode(), hashlib.sha256).digest()
    ).decode()
    assert issued["credential"] == expected
    assert _verify(issuer, issued)

    # The default SHA-1 profile is a different deployment contract.
    assert not verify_credential(
        SECRET, issued["username"], issued["credential"], PROFILE_HMAC_SHA1
    )
    assert verify_credential(
        SECRET, issued["username"], issued["credential"], PROFILE_HMAC_SHA256
    )

    with pytest.raises(TurnCredentialError) as error:
        _issuer(profile="hmac-sha512")
    assert error.value.code == "turn_profile_invalid"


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
    monkeypatch.setenv("OZMA_TURN_SECRET_FILE", "/run/secrets/ozma-turn")
    monkeypatch.setenv("OZMA_TURN_PREVIOUS_SECRET", PREVIOUS_SECRET)
    monkeypatch.setenv("OZMA_TURN_REALM", "relay.example")
    monkeypatch.setenv("OZMA_TURN_CREDENTIAL_PROFILE", "hmac-sha256")
    monkeypatch.setenv("OZMA_TURN_TTL_SECONDS", "900")
    config = Config.from_env()
    assert config.turn_servers == "turn:relay.example:3478?transport=udp"
    assert config.turn_secret == SECRET
    assert config.turn_secret_file == "/run/secrets/ozma-turn"
    assert config.turn_previous_secret == PREVIOUS_SECRET
    assert config.turn_realm == "relay.example"
    assert config.turn_credential_profile == "hmac-sha256"
    assert config.turn_ttl_seconds == 900

    for name in [
        "OZMA_TURN_SERVERS",
        "OZMA_TURN_SECRET",
        "OZMA_TURN_SECRET_FILE",
        "OZMA_TURN_PREVIOUS_SECRET",
        "OZMA_TURN_PREVIOUS_SECRET_FILE",
        "OZMA_TURN_REALM",
        "OZMA_TURN_CREDENTIAL_PROFILE",
        "OZMA_TURN_TTL_SECONDS",
    ]:
        monkeypatch.delenv(name, raising=False)
    defaults = Config.from_env()
    assert defaults.turn_servers == ""
    assert defaults.turn_secret == ""
    assert defaults.turn_secret_file == ""
    assert defaults.turn_previous_secret == ""
    assert defaults.turn_previous_secret_file == ""
    assert defaults.turn_realm == "ozma"
    assert defaults.turn_credential_profile == "hmac-sha1"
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
    assert body["username"].endswith(":node-a:ozma")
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
    assert response.json()["username"].endswith(":node-a:ozma")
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
    assert credentials["username"].endswith(
        ":node-a._ozma._udp.local.:ozma"
    )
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
