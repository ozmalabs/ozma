from __future__ import annotations

from dataclasses import replace
from datetime import datetime, timedelta, timezone
import hashlib
import json
from types import SimpleNamespace
from urllib.parse import quote

import pytest
from fastapi.testclient import TestClient

import controller.api as api_module
from controller.api import build_app
from controller.auth import AuthConfig, create_jwt, hash_password, verify_jwt
from controller.delivery_offers import (
    DeliveryOffer,
    OfferEvidence,
    OfferEvidenceKind,
    OfferGrant,
    OfferReadiness,
)
from controller.media_index import MediaIndex, ProviderMediaItem
from controller.scenarios import ScenarioManager
from controller.state import AppState
from controller.transport import IdentityKeyPair

pytestmark = pytest.mark.unit

SCOPE = "viewer:alice"
USER_ID = "alice"
AUDIENCE = "ozma-media-content"


def _content_url(offer_id: str) -> str:
    return f"/api/v1/media/offers/{quote(offer_id, safe='')}/content"


def _binding(record: SimpleNamespace) -> dict[str, str]:
    return {
        "offer_id": record.offer.offer_id,
        "grant_id": record.grant.grant_id,
        "source_revision": record.offer.source_revision,
        "principal_scope": SCOPE,
    }


def _sign_claims(
    keypair: IdentityKeyPair,
    *,
    subject: str = USER_ID,
    extra: dict | None = None,
    scopes: list[str] | None = None,
    audience: str = AUDIENCE,
    expires_in: int = 300,
) -> str:
    return create_jwt(
        keypair,
        ["read"] if scopes is None else list(scopes),
        expiry_seconds=expires_in,
        subject=subject,
        audience=audience,
        extra_claims=extra,
    )


def _cookie_request(
    client: TestClient, method: str, url: str, ticket: str,
    headers: dict[str, str] | None = None,
):
    client.cookies.clear()
    request_headers = {"Cookie": f"ozma_media_content={ticket}"}
    if headers:
        request_headers.update(headers)
    return client.request(method, url, headers=request_headers)


def _issue_ticket(client: TestClient, keypair: IdentityKeyPair, offer_id: str):
    response = client.post(
        f"/api/v1/media/offers/{quote(offer_id, safe='')}/content-ticket",
        headers={
            "Authorization": "Bearer "
            + create_jwt(keypair, ["read"], subject=USER_ID),
        },
    )
    assert response.status_code == 200, response.text
    return response


def _controller(tmp_path, keypair, **ticket_keys):
    state = AppState()
    return build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair, **ticket_keys,
    )

def _build_env(tmp_path, monkeypatch, **ticket_keys):
    root = tmp_path / "library"
    root.mkdir()
    index_path = tmp_path / "media.sqlite"
    index = MediaIndex(index_path)
    now = datetime.now(timezone.utc)
    specs = (
        ("first", "First.mp4", b"first synthetic media bytes" * 8, "grant:first"),
        ("second", "Second.mp4", b"second synthetic media bytes" * 8, "grant:second"),
    )
    catalog_items = []
    prepared = []
    for key, filename, content, grant_id in specs:
        path = root / filename
        path.write_bytes(content)
        digest = hashlib.sha256(content).hexdigest()
        path_digest = hashlib.sha256(str(path.resolve()).encode()).hexdigest()
        item_id = hashlib.sha256(filename.encode()).hexdigest()
        raw_reference = {"root_index": 0, "relative_path": filename}
        item = ProviderMediaItem(
            provider="ozma-local",
            provider_item_id=item_id,
            principal_scope=SCOPE,
            title=path.stem,
            media_type="movie",
            source_revision=digest,
            raw_reference=raw_reference,
            observed_at=now.isoformat(),
        )
        catalog_items.append(item)
        prepared.append((
            key, filename, content, digest, path_digest, item_id, grant_id, item,
        ))
    index.sync(
        "ozma-local", SCOPE, catalog_items,
        cursor="c1", completed=True, full_scan=True, checked_at=now,
    )
    records = {}
    for (
        key, filename, content, digest, path_digest, item_id, grant_id, item,
    ) in prepared:
        evidence = OfferEvidence(
            kind=OfferEvidenceKind.destination_readback,
            source_revision=digest,
            observed_at=now,
            reference=f"local-readback:{item_id}",
            provider_item_id=item_id,
            content_sha256=digest,
            destination_path_sha256=path_digest,
            video_codec="h264",
            width=32,
            height=18,
        )
        offer = DeliveryOffer(
            offer_id=f"ozma-local:{item_id}",
            work_id=f"asset:ozma-local:{item_id}",
            edition_id=f"ozma-local:{item_id}",
            rendition_id="source",
            provider="ozma-local",
            provider_item_id=item_id,
            principal_scope=SCOPE,
            source_revision=digest,
            readiness=OfferReadiness.ready,
            observed_at=now,
            width=32,
            height=18,
            video_codec="h264",
            verified_readiness_evidence=evidence,
        )
        grant = OfferGrant(
            grant_id=grant_id,
            offer_id=offer.offer_id,
            principal_scope=SCOPE,
            permissions=frozenset({"playback.read"}),
            valid_from=now - timedelta(minutes=1),
            valid_until=now + timedelta(hours=1),
        )
        index.put_delivery_offer(offer)
        index.put_offer_grant(grant)
        records[key] = SimpleNamespace(
            key=key,
            filename=filename,
            content=content,
            item=item,
            evidence=evidence,
            offer=offer,
            grant=grant,
            url=_content_url(offer.offer_id),
        )

    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(index_path))
    monkeypatch.setenv("OZMA_MEDIA_PRINCIPAL_SCOPE", SCOPE)
    monkeypatch.setenv("OZMA_MEDIA_PRINCIPAL_USER_ID", USER_ID)
    monkeypatch.setenv("OZMA_MEDIA_SOURCE_ROOTS", json.dumps([str(root)]))
    for name in (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_KODI_DEVICE_ID", "OZMA_MEDIA_KODI_TARGET",
    ):
        monkeypatch.delenv(name, raising=False)
    keypair = IdentityKeyPair.generate()
    app = _controller(tmp_path, keypair, **ticket_keys)
    app.state.test_jwt_keypair = keypair
    return SimpleNamespace(
        app=app,
        client=TestClient(app),
        keypair=keypair,
        index=index,
        index_path=index_path,
        root=root,
        now=now,
        first=records["first"],
        second=records["second"],
    )


def test_media_keys_rotate_independently_of_login_and_grant(tmp_path, monkeypatch):
    previous = IdentityKeyPair.generate()
    current = IdentityKeyPair.generate()
    env = _build_env(tmp_path, monkeypatch, media_ticket_keypair=previous)
    url = env.first.url
    with env.client as client:
        old = _issue_ticket(client, env.keypair, env.first.offer.offer_id).cookies['ozma_media_content']

    with TestClient(_controller(
        tmp_path, env.keypair, media_ticket_keypair=current,
        media_ticket_previous_public_key=previous.public_key,
    )) as client:
        new = _issue_ticket(client, env.keypair, env.first.offer.offer_id).cookies['ozma_media_content']
        assert verify_jwt(new, current.public_key, expected_audience=AUDIENCE)
        assert not verify_jwt(new, previous.public_key, expected_audience=AUDIENCE)
        for ticket in (old, new):
            assert _cookie_request(client, 'GET', url, ticket).status_code == 200
        for key in (current, previous):
            login = create_jwt(key, ['read'], subject=USER_ID)
            assert client.get('/api/v1/users/me', headers={'Authorization': 'Bearer ' + login}).status_code == 401
        wrong = _sign_claims(env.keypair, extra=_binding(env.first))
        assert _cookie_request(client, 'GET', url, wrong).status_code == 401

    with TestClient(_controller(tmp_path, env.keypair, media_ticket_keypair=current)) as client:
        assert _cookie_request(client, 'GET', url, old).status_code == 401
        assert _cookie_request(client, 'GET', url, new).status_code == 200
        assert env.index.revoke_offer_grant(SCOPE, env.first.grant.grant_id)
        assert _cookie_request(client, 'GET', url, new).status_code == 404

def test_login_uses_only_controller_signer(tmp_path):
    state = AppState()
    login, media = IdentityKeyPair.generate(), IdentityKeyPair.generate()
    app = build_app(
        state, ScenarioManager(tmp_path / 'scenarios.json', state),
        auth_config=AuthConfig(enabled=True, password_hash=hash_password('synthetic')),
        jwt_keypair=login, media_ticket_keypair=media,
    )
    with TestClient(app) as client:
        response = client.post('/api/v1/auth/token', json={'password': 'synthetic'})
        assert response.status_code == 200
        token = response.json()['token']
        assert verify_jwt(token, login.public_key)['sub'] == 'admin'
        assert verify_jwt(token, media.public_key) is None

def test_public_only_media_verifier_cannot_issue(tmp_path, monkeypatch):
    media = IdentityKeyPair.generate()
    env = _build_env(tmp_path, monkeypatch, media_ticket_public_key=media.public_key)
    with env.client as client:
        ticket = _sign_claims(media, extra=_binding(env.first))
        assert _cookie_request(client, 'GET', env.first.url, ticket).status_code == 200
        bearer = create_jwt(env.keypair, ['read'], subject=USER_ID)
        response = client.post(env.first.url + '-ticket', headers={'Authorization': 'Bearer ' + bearer})
        assert response.status_code == 503
        assert not response.cookies

def test_invalid_media_authority_fails_at_build(tmp_path):
    login = IdentityKeyPair.generate()
    media = IdentityKeyPair.generate()
    for settings in (
        dict(media_ticket_keypair=login),
        dict(media_ticket_keypair=False),
        dict(media_ticket_keypair=replace(media, private_key=login.private_key[:32] + media.public_key)),
        dict(media_ticket_public_key=login.public_key),
        dict(media_ticket_public_key=b'\x00' * 32),
        dict(media_ticket_previous_public_key=media.public_key),
        dict(media_ticket_keypair=media, media_ticket_public_key=media.public_key),
        *(dict(media_ticket_keypair=media, media_ticket_previous_public_key=key)
          for key in (login.public_key, media.public_key, b'', media.private_key)),
    ):
        with pytest.raises(ValueError, match='(?i)media ticket'):
            _controller(tmp_path, login, **settings)

def test_content_ticket_issues_exact_binding_claims_and_scoped_cookie(
    tmp_path, monkeypatch,
):
    env = _build_env(tmp_path, monkeypatch)
    with env.client as client:
        response = _issue_ticket(client, env.keypair, env.first.offer.offer_id)
        assert response.json() == {
            "content_url": env.first.url,
            "expires_in": 300,
        }
        ticket = response.cookies.get("ozma_media_content")
        assert ticket
        assert ticket not in response.text
        raw_cookie = response.headers.get("set-cookie", "")
        assert raw_cookie.startswith("ozma_media_content=")
        assert f"Path={env.first.url}" in raw_cookie
        assert "Max-Age=300" in raw_cookie
        assert "HttpOnly" in raw_cookie
        assert "samesite=strict" in raw_cookie.lower()
        assert "Secure" not in raw_cookie

        claims = verify_jwt(
            ticket, env.keypair.public_key, expected_audience=AUDIENCE,
        )
        assert claims is not None
        assert claims["sub"] == USER_ID
        assert claims["scopes"] == ["read"]
        assert claims["offer_id"] == env.first.offer.offer_id
        assert claims["grant_id"] == env.first.grant.grant_id
        assert claims["source_revision"] == env.first.offer.source_revision
        assert claims["principal_scope"] == SCOPE
        assert claims["exp"] - claims["iat"] == 300

        head = client.head(env.first.url)
        assert head.status_code == 200
        assert head.content == b""
        assert int(head.headers["Content-Length"]) == len(env.first.content)

        ranged = client.get(
            env.first.url, headers={"Range": "bytes=3-10"},
        )
        assert ranged.status_code == 206
        assert ranged.content == env.first.content[3:11]
        assert ranged.headers["Content-Range"] == (
            f"bytes 3-10/{len(env.first.content)}"
        )

        full = client.get(env.first.url)
        assert full.status_code == 200
        assert full.content == env.first.content


def test_bearer_auth_remains_compatible_with_non_media_jwt_without_binding_claims(
    tmp_path, monkeypatch,
):
    env = _build_env(tmp_path, monkeypatch)
    alice = create_jwt(env.keypair, ["read"], subject=USER_ID)
    bob = create_jwt(env.keypair, ["read"], subject="bob")
    write_only = create_jwt(env.keypair, ["write"], subject=USER_ID)
    with env.client as client:
        client.cookies.clear()
        assert client.get(env.first.url).status_code == 401
        assert client.get(
            env.first.url, headers={"Authorization": f"Bearer {bob}"},
        ).status_code == 403
        assert client.get(
            env.first.url, headers={"Authorization": f"Bearer {write_only}"},
        ).status_code == 403
        head = client.head(
            env.first.url, headers={"Authorization": f"Bearer {alice}"},
        )
        assert head.status_code == 200
        ranged = client.get(
            env.first.url,
            headers={
                "Authorization": f"Bearer {alice}",
                "Range": "bytes=0-4",
            },
        )
        assert ranged.status_code == 206
        assert ranged.content == env.first.content[:5]
        full = client.get(
            env.first.url, headers={"Authorization": f"Bearer {alice}"},
        )
        assert full.status_code == 200
        assert full.content == env.first.content
        assert client.get(env.first.url, headers={"Authorization": f"Bearer {bob}"}).status_code == 403


def test_cookie_rejected_for_wrong_offer_and_synthetic_second_offer(
    tmp_path, monkeypatch,
):
    env = _build_env(tmp_path, monkeypatch)
    with env.client as client:
        first_ticket = _issue_ticket(
            client, env.keypair, env.first.offer.offer_id,
        ).cookies.get("ozma_media_content")
        second_ticket = _issue_ticket(
            client, env.keypair, env.second.offer.offer_id,
        ).cookies.get("ozma_media_content")
        assert first_ticket and second_ticket

        crossed = _cookie_request(
            client, "GET", env.second.url, first_ticket,
        )
        assert crossed.status_code == 401
        assert env.second.content not in crossed.content
        reverse = _cookie_request(
            client, "GET", env.first.url, second_ticket,
        )
        assert reverse.status_code == 401

        assert _cookie_request(
            client, "GET", env.first.url, first_ticket,
        ).status_code == 200
        assert _cookie_request(
            client, "GET", env.second.url, second_ticket,
        ).status_code == 200

        # A signed ticket whose offer claim names another offer is rejected
        # before the content handler even though its signature is valid.
        binding = _binding(env.first)
        wrong_offer_ticket = _sign_claims(
            env.keypair,
            extra={**binding, "offer_id": env.second.offer.offer_id},
        )
        assert _cookie_request(
            client, "GET", env.first.url, wrong_offer_ticket,
        ).status_code == 401


def test_cookie_rejected_after_grant_revoked_or_replaced(tmp_path, monkeypatch):
    env = _build_env(tmp_path, monkeypatch)
    with env.client as client:
        old_ticket = _issue_ticket(
            client, env.keypair, env.first.offer.offer_id,
        ).cookies.get("ozma_media_content")
        assert old_ticket
        assert _cookie_request(
            client, "GET", env.first.url, old_ticket,
        ).status_code == 200

        assert env.index.revoke_offer_grant(SCOPE, env.first.grant.grant_id)
        revoked = _cookie_request(
            client, "GET", env.first.url, old_ticket,
        )
        assert revoked.status_code == 404
        assert env.first.content not in revoked.content
        assert _cookie_request(
            client, "HEAD", env.first.url, old_ticket,
        ).status_code == 404

        renewed = replace(env.first.grant, grant_id="grant:first:renewed")
        env.index.put_offer_grant(renewed)
        replaced = _cookie_request(
            client, "GET", env.first.url, old_ticket,
        )
        assert replaced.status_code == 404
        assert env.first.content not in replaced.content

        new_ticket = _issue_ticket(
            client, env.keypair, env.first.offer.offer_id,
        ).cookies.get("ozma_media_content")
        assert new_ticket
        claims = verify_jwt(
            new_ticket, env.keypair.public_key, expected_audience=AUDIENCE,
        )
        assert claims is not None
        assert claims["grant_id"] == renewed.grant_id
        assert _cookie_request(
            client, "GET", env.first.url, new_ticket,
        ).status_code == 200


def test_cookie_rejected_after_offer_source_revision_replaced(
    tmp_path, monkeypatch,
):
    env = _build_env(tmp_path, monkeypatch)
    with env.client as client:
        old_ticket = _issue_ticket(
            client, env.keypair, env.first.offer.offer_id,
        ).cookies.get("ozma_media_content")
        assert old_ticket

        new_revision = "revision:re-read"
        new_time = env.first.offer.observed_at + timedelta(seconds=1)
        updated_item = replace(
            env.first.item,
            source_revision=new_revision,
            observed_at=new_time.isoformat(),
        )
        env.index.sync(
            "ozma-local", SCOPE, [updated_item],
            cursor="c2", completed=True, full_scan=True, checked_at=new_time,
        )
        updated_evidence = replace(
            env.first.evidence,
            source_revision=new_revision,
            observed_at=new_time,
        )
        updated_offer = replace(
            env.first.offer,
            source_revision=new_revision,
            observed_at=new_time,
            verified_readiness_evidence=updated_evidence,
        )
        assert env.index.put_delivery_offer(updated_offer)

        stale = _cookie_request(
            client, "GET", env.first.url, old_ticket,
        )
        assert stale.status_code == 404
        assert env.first.content not in stale.content

        new_ticket = _issue_ticket(
            client, env.keypair, env.first.offer.offer_id,
        ).cookies.get("ozma_media_content")
        assert new_ticket
        claims = verify_jwt(
            new_ticket, env.keypair.public_key, expected_audience=AUDIENCE,
        )
        assert claims is not None
        assert claims["source_revision"] == new_revision
        assert _cookie_request(
            client, "GET", env.first.url, new_ticket,
        ).status_code == 200


def test_cookie_rejects_wrong_principal_subject_and_scope(tmp_path, monkeypatch):
    env = _build_env(tmp_path, monkeypatch)
    binding = _binding(env.first)
    with env.client as client:
        wrong_subject = _sign_claims(
            env.keypair, subject="bob", extra=binding,
        )
        assert _cookie_request(
            client, "GET", env.first.url, wrong_subject,
        ).status_code == 403

        for overrides in (
            {"principal_scope": "viewer:bob"},
            {"grant_id": "grant:other"},
            {"source_revision": "revision:other"},
        ):
            ticket = _sign_claims(
                env.keypair, extra={**binding, **overrides},
            )
            denied = _cookie_request(client, "GET", env.first.url, ticket)
            assert denied.status_code == 404
            assert env.first.content not in denied.content


def test_cookie_rejects_missing_binding_expired_wrong_audience_and_wrong_key(
    tmp_path, monkeypatch,
):
    env = _build_env(tmp_path, monkeypatch)
    binding = _binding(env.first)
    with env.client as client:
        missing_grant = dict(binding)
        missing_grant.pop("grant_id")
        assert _cookie_request(
            client,
            "GET",
            env.first.url,
            _sign_claims(env.keypair, extra=missing_grant),
        ).status_code == 401

        legacy_viewer_only = create_jwt(
            env.keypair, ["read"], subject=USER_ID, audience=AUDIENCE,
        )
        assert _cookie_request(
            client, "GET", env.first.url, legacy_viewer_only,
        ).status_code == 401

        expired = _sign_claims(env.keypair, extra=binding, expires_in=-5)
        assert _cookie_request(
            client, "GET", env.first.url, expired,
        ).status_code == 401

        wrong_audience = _sign_claims(
            env.keypair, extra=binding, audience="other-audience",
        )
        assert _cookie_request(
            client, "GET", env.first.url, wrong_audience,
        ).status_code == 401

        other_keypair = IdentityKeyPair.generate()
        wrong_key = _sign_claims(other_keypair, extra=binding)
        assert _cookie_request(
            client, "GET", env.first.url, wrong_key,
        ).status_code == 401


def test_cookie_range_request_after_ticket_expiry_is_rejected(
    tmp_path, monkeypatch,
):
    import time as time_module

    env = _build_env(tmp_path, monkeypatch)
    with env.client as client:
        ticket = _issue_ticket(
            client, env.keypair, env.first.offer.offer_id,
        ).cookies.get("ozma_media_content")
        assert ticket
        assert _cookie_request(
            client, "GET", env.first.url, ticket,
            headers={"Range": "bytes=0-3"},
        ).status_code == 206
        future = time_module.time() + 301
        monkeypatch.setitem(
            api_module.verify_jwt.__globals__, "time",
            SimpleNamespace(time=lambda: future),
        )
        expired_range = _cookie_request(
            client, "GET", env.first.url, ticket,
            headers={"Range": "bytes=0-3"},
        )
        assert expired_range.status_code == 401
        assert env.first.content not in expired_range.content


def test_bound_ticket_is_cookie_only_not_bearer_ws_or_controller_session(
    tmp_path, monkeypatch,
):
    from starlette.websockets import WebSocketDisconnect

    env = _build_env(tmp_path, monkeypatch)
    with env.client as client:
        ticket = _issue_ticket(
            client, env.keypair, env.first.offer.offer_id,
        ).cookies.get("ozma_media_content")
        assert ticket
        client.cookies.clear()
        bearer = {"Authorization": f"Bearer {ticket}"}
        assert client.get(env.first.url, headers=bearer).status_code == 401
        assert client.get("/api/v1/users/me", headers=bearer).status_code == 401
        assert client.get(
            "/api/v1/media/catalog/search?q=First", headers=bearer,
        ).status_code == 401
        assert client.post(
            f"/api/v1/media/offers/{quote(env.first.offer.offer_id, safe='')}"
            "/content-ticket",
            headers=bearer,
        ).status_code == 401

        with pytest.raises(WebSocketDisconnect) as exc:
            with client.websocket_connect(f"/api/v1/events?token={ticket}"):
                pass
        assert exc.value.code == 4001

        alice = create_jwt(env.keypair, ["read"], subject=USER_ID)
        alice_header = {"Authorization": f"Bearer {alice}"}
        assert client.get("/api/v1/users/me", headers=alice_header).status_code == 200
        assert client.get(
            "/api/v1/media/catalog/search?q=First", headers=alice_header,
        ).status_code == 200
        with client.websocket_connect(f"/api/v1/events?token={alice}") as ws:
            assert ws.receive_json()["type"] == "snapshot"

        # The same signed ticket still works as the scoped delivery cookie.
        assert _cookie_request(
            client, "GET", env.first.url, ticket,
        ).status_code == 200


def test_cookie_rechecks_active_grant_on_access(tmp_path, monkeypatch):
    env = _build_env(tmp_path, monkeypatch)
    with env.client as client:
        ticket = _issue_ticket(
            client, env.keypair, env.first.offer.offer_id,
        ).cookies.get("ozma_media_content")
        assert ticket
        runtime_index = env.app.state.media_catalog_runtime[0]
        monkeypatch.setattr(
            runtime_index, "offer_grant_is_active", lambda *_args, **_kwargs: False,
        )
        denied = _cookie_request(client, "GET", env.first.url, ticket)
        assert denied.status_code == 404
        assert env.first.content not in denied.content
        assert _cookie_request(
            client, "HEAD", env.first.url, ticket,
        ).status_code == 404


def test_content_ticket_issuance_requires_bound_viewer_and_exact_offer(
    tmp_path, monkeypatch,
):
    env = _build_env(tmp_path, monkeypatch)
    bob = create_jwt(env.keypair, ["read"], subject="bob")
    with env.client as client:
        denied = client.post(
            f"/api/v1/media/offers/{quote(env.first.offer.offer_id, safe='')}"
            "/content-ticket",
            headers={"Authorization": f"Bearer {bob}"},
        )
        assert denied.status_code == 403
        response = client.post(
            "/api/v1/media/offers/missing-offer/content-ticket",
            headers={
                "Authorization": "Bearer "
                + create_jwt(env.keypair, ["read"], subject=USER_ID),
            },
        )
        assert response.status_code == 404
