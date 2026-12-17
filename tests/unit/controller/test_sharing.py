# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit tests for sharing.py — grant creation, expiry, peer management."""
import base64
import json
import os
import stat
import sys
import time
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit


@pytest.fixture
def sharing_mgr(tmp_path):
    from sharing import SharingManager
    # Legacy/unowned resources: the controller treats an empty owner as
    # shareable, so this resolver preserves the pre-ownership tests.
    return SharingManager(
        tmp_path / "shares.json",
        controller_id="ctrl-local",
        ownership_resolver=lambda _resource_type, _resource_id: "",
    )


class TestShareGrants:
    def test_create_grant(self, sharing_mgr):
        g = sharing_mgr.create_grant(
            grantor_user_id="u-alice",
            grantee_user_id="u-bob",
            resource_type="service",
            resource_id="svc-jellyfin",
        )
        assert g.active
        assert not g.revoked
        assert g.grantor_user_id == "u-alice"
        assert g.grantee_user_id == "u-bob"

    def test_get_grant(self, sharing_mgr):
        g = sharing_mgr.create_grant("u-a", "u-b", "service", "svc-1")
        fetched = sharing_mgr.get_grant(g.id)
        assert fetched is not None
        assert fetched.id == g.id

    def test_revoke_grant(self, sharing_mgr):
        g = sharing_mgr.create_grant("u-a", "u-b", "service", "svc-1")
        assert sharing_mgr.revoke_grant(g.id)
        revoked = sharing_mgr.get_grant(g.id)
        assert revoked is not None
        assert revoked.revoked
        assert not revoked.active

    def test_revoke_nonexistent_returns_false(self, sharing_mgr):
        assert not sharing_mgr.revoke_grant("no-such-id")

    def test_list_grants_for_user(self, sharing_mgr):
        sharing_mgr.create_grant("u-alice", "u-bob", "service", "s1")
        sharing_mgr.create_grant("u-alice", "u-bob", "service", "s2")
        sharing_mgr.create_grant("u-carol", "u-dave", "service", "s3")
        bobs = sharing_mgr.list_grants_for_user("u-bob")
        assert len(bobs) == 2

    def test_list_grants_from_user(self, sharing_mgr):
        sharing_mgr.create_grant("u-alice", "u-bob", "service", "s1")
        sharing_mgr.create_grant("u-alice", "u-carol", "service", "s2")
        alices = sharing_mgr.list_grants_from_user("u-alice")
        assert len(alices) == 2

    def test_revoked_grant_excluded_from_active_lists(self, sharing_mgr):
        g = sharing_mgr.create_grant("u-alice", "u-bob", "service", "s1")
        sharing_mgr.revoke_grant(g.id)
        assert not sharing_mgr.list_grants_for_user("u-bob")
        assert not sharing_mgr.list_grants_from_user("u-alice")

    def test_grant_with_permissions(self, sharing_mgr):
        g = sharing_mgr.create_grant(
            "u-a", "u-b", "service", "svc-1",
            permissions=["read", "download"],
        )
        assert "read" in g.permissions
        assert "download" in g.permissions

    def test_grant_with_alias(self, sharing_mgr):
        g = sharing_mgr.create_grant(
            "u-a", "u-b", "service", "svc-1", alias="myjellyfin",
        )
        found = sharing_mgr.find_grant_by_alias("myjellyfin", "u-b")
        assert found is not None
        assert found.id == g.id

    def test_grant_with_expiry(self):
        from sharing import ShareGrant
        g = ShareGrant(
            id="g-exp", grantor_user_id="u-a", grantee_user_id="u-b",
            resource_type="service", resource_id="svc-1",
            expires_at=time.time() - 1,   # already expired
        )
        assert g.expired
        assert not g.active

    def test_persistence(self, tmp_path):
        from sharing import SharingManager
        resolver = lambda _resource_type, _resource_id: ""
        mgr1 = SharingManager(tmp_path / "shares.json",
                              ownership_resolver=resolver)
        g = mgr1.create_grant("u-a", "u-b", "service", "svc-1")
        mgr2 = SharingManager(tmp_path / "shares.json",
                              ownership_resolver=resolver)
        assert mgr2.get_grant(g.id) is not None


class TestPeers:
    def test_add_peer(self, sharing_mgr):
        p = sharing_mgr.add_peer(
            controller_id="ctrl-bob",
            owner_user_id="u-alice",
            name="Bob's Controller",
            host="192.168.1.5",
        )
        assert p.id == "ctrl-bob"
        assert sharing_mgr.get_peer("ctrl-bob") is not None

    def test_add_peer_with_port(self, sharing_mgr):
        p = sharing_mgr.add_peer("ctrl-x", "u-1", "X Ctrl", "10.0.0.5", port=7390)
        assert p.port == 7390

    def test_peer_https_origin_is_validated_and_persisted(self, tmp_path):
        from sharing import SharingManager
        path = tmp_path / "shares.json"
        manager = SharingManager(path, ownership_resolver=lambda _t, _i: "")
        peer = manager.add_peer(
            "ctrl-secure", "u-1", "Secure", "192.0.2.10",
            api_origin="https://media.example.test",
        )
        reloaded = SharingManager(path, ownership_resolver=lambda _t, _i: "")
        assert peer.api_origin == "https://media.example.test"
        assert reloaded.get_peer("ctrl-secure").api_origin == "https://media.example.test"
        with pytest.raises(ValueError, match="HTTPS origin"):
            manager.add_peer(
                "ctrl-insecure", "u-1", "Insecure", "192.0.2.11",
                api_origin="http://media.example.test",
            )

    def test_remove_peer(self, sharing_mgr):
        sharing_mgr.add_peer("ctrl-x", "u-1", "X", "10.0.0.5")
        assert sharing_mgr.remove_peer("ctrl-x")
        assert sharing_mgr.get_peer("ctrl-x") is None

    def test_remove_nonexistent_peer_returns_false(self, sharing_mgr):
        assert not sharing_mgr.remove_peer("no-such-ctrl")

    def test_list_peers(self, sharing_mgr):
        sharing_mgr.add_peer("ctrl-a", "u-1", "A", "10.0.0.1")
        sharing_mgr.add_peer("ctrl-b", "u-1", "B", "10.0.0.2")
        assert len(sharing_mgr.list_peers()) == 2


def _reencode_payload(token: str, mutate) -> str:
    prefix, payload, _signature = token.split(".")
    padded = payload + "=" * (-len(payload) % 4)
    claims = json.loads(base64.urlsafe_b64decode(padded))
    mutate(claims)
    replacement = base64.urlsafe_b64encode(
        json.dumps(claims, separators=(",", ":")).encode()
    ).rstrip(b"=").decode()
    return f"{prefix}.{replacement}.{_signature}"


class TestGrantTokens:
    def test_valid_token_binds_grant_and_audience(self, sharing_mgr):
        grant = sharing_mgr.create_grant("u-a", "u-b", "service", "svc-1")
        token = sharing_mgr.issue_grant_token(grant, audience="ctrl-peer")
        claims = sharing_mgr.verify_grant_token(token, "ctrl-peer")
        assert claims is not None
        assert claims["grant_id"] == grant.id
        assert claims["grantor"] == "u-a"
        assert claims["grantee"] == "u-b"
        assert claims["resource_id"] == "svc-1"
        assert claims["aud"] == "ctrl-peer"
        assert claims["ver"] == 1
        assert claims["profile"] == "ozma-share-grant-v1"
        assert claims["scope"] == ["read"]
        assert claims["exp"] > claims["iat"]

    def test_expired_token_rejected(self, sharing_mgr, monkeypatch):
        grant = sharing_mgr.create_grant("u-a", "u-b", "service", "svc-1")
        token = sharing_mgr.issue_grant_token(grant, audience="ctrl-peer", ttl=30)
        original_time = time.time
        monkeypatch.setattr("sharing.time.time", lambda: original_time() + 3600)
        assert sharing_mgr.verify_grant_token(token, "ctrl-peer") is None

    def test_wrong_audience_rejected(self, sharing_mgr):
        grant = sharing_mgr.create_grant("u-a", "u-b", "service", "svc-1")
        token = sharing_mgr.issue_grant_token(grant, audience="ctrl-peer")
        assert sharing_mgr.verify_grant_token(token, "ctrl-other") is None

    def test_tampered_payload_rejected(self, sharing_mgr):
        grant = sharing_mgr.create_grant("u-a", "u-b", "service", "svc-1")
        token = sharing_mgr.issue_grant_token(grant, audience="ctrl-peer")
        tampered = _reencode_payload(token, lambda c: c.update({"grantee": "u-evil"}))
        assert sharing_mgr.verify_grant_token(tampered, "ctrl-peer") is None

    def test_tampered_signature_rejected(self, sharing_mgr):
        grant = sharing_mgr.create_grant("u-a", "u-b", "service", "svc-1")
        token = sharing_mgr.issue_grant_token(grant, audience="ctrl-peer")
        prefix, payload, signature = token.split(".")
        flipped = ("A" if signature[0] != "A" else "B") + signature[1:]
        assert sharing_mgr.verify_grant_token(
            f"{prefix}.{payload}.{flipped}", "ctrl-peer"
        ) is None

    def test_wrong_resource_rejected(self, sharing_mgr):
        grant = sharing_mgr.create_grant("u-a", "u-b", "service", "svc-1")
        token = sharing_mgr.issue_grant_token(grant, audience="ctrl-peer")
        assert sharing_mgr.verify_grant_token(
            token, "ctrl-peer", expected_resource_id="svc-2"
        ) is None

    def test_revoked_grant_token_rejected(self, sharing_mgr):
        grant = sharing_mgr.create_grant("u-a", "u-b", "service", "svc-1")
        token = sharing_mgr.issue_grant_token(grant, audience="ctrl-peer")
        sharing_mgr.revoke_grant(grant.id)
        assert sharing_mgr.verify_grant_token(token, "ctrl-peer") is None

    def test_token_from_foreign_key_rejected(self, tmp_path):
        from sharing import SharingManager
        resolver = lambda _t, _i: ""
        issuer = SharingManager(tmp_path / "a.json", controller_id="ctrl-a",
                                ownership_resolver=resolver)
        verifier = SharingManager(tmp_path / "b.json", controller_id="ctrl-a",
                                  ownership_resolver=resolver)
        grant = issuer.create_grant("u-a", "u-b", "service", "svc-1")
        token = issuer.issue_grant_token(grant, audience="ctrl-peer")
        # The verifier has a different key file, so the MAC cannot match.
        assert verifier.verify_grant_token(token, "ctrl-peer") is None


class TestGrantOwnership:
    def _manager(self, tmp_path, owner):
        from sharing import SharingManager
        return SharingManager(
            tmp_path / "shares.json",
            controller_id="ctrl-local",
            ownership_resolver=lambda _resource_type, _resource_id: owner,
        )

    def test_owner_can_create_grant(self, tmp_path):
        mgr = self._manager(tmp_path, "u-owner")
        grant = mgr.create_grant("u-owner", "u-bob", "node", "node-1")
        assert grant.resource_id == "node-1"

    def test_non_owner_is_denied(self, tmp_path):
        from sharing import GrantOwnershipError
        mgr = self._manager(tmp_path, "u-owner")
        with pytest.raises(GrantOwnershipError):
            mgr.create_grant("u-other", "u-bob", "node", "node-1")

    def test_unknown_resource_fails_closed(self, tmp_path):
        from sharing import GrantOwnershipError
        mgr = self._manager(tmp_path, None)
        with pytest.raises(GrantOwnershipError):
            mgr.create_grant("u-owner", "u-bob", "service", "missing")

    def test_app_requires_admin(self, tmp_path):
        from sharing import GrantOwnershipError
        mgr = self._manager(tmp_path, None)
        with pytest.raises(GrantOwnershipError):
            mgr.create_grant("u-owner", "u-bob", "app", "com.example.app")
        grant = mgr.create_grant(
            "u-owner", "u-bob", "app", "com.example.app", is_admin=True
        )
        assert grant.resource_type == "app"

    def test_missing_resolver_fails_closed(self, tmp_path):
        from sharing import GrantOwnershipError, SharingManager
        mgr = SharingManager(tmp_path / "shares.json", controller_id="ctrl-local")
        with pytest.raises(GrantOwnershipError):
            mgr.create_grant("u-owner", "u-bob", "node", "node-1")


class TestShareFilePermissions:
    def test_state_key_and_directory_are_private(self, tmp_path):
        from sharing import SharingManager
        state_dir = tmp_path / "sharing"
        mgr = SharingManager(
            state_dir / "shares.json",
            controller_id="ctrl-local",
            ownership_resolver=lambda _t, _i: "",
        )
        mgr.create_grant("u-a", "u-b", "service", "svc-1")
        assert stat.S_IMODE(os.stat(state_dir / "shares.json").st_mode) == 0o600
        assert stat.S_IMODE(os.stat(state_dir / "shares.key").st_mode) == 0o600
        assert stat.S_IMODE(os.stat(state_dir).st_mode) == 0o700

    def test_legacy_state_file_permissions_are_tightened(self, tmp_path):
        from sharing import SharingManager
        path = tmp_path / "shares.json"
        path.write_text('{"grants": [], "peers": []}')
        os.chmod(path, 0o644)
        SharingManager(path, controller_id="ctrl-local",
                       ownership_resolver=lambda _t, _i: "")
        assert stat.S_IMODE(os.stat(path).st_mode) == 0o600


class TestPeerProxyToken:
    async def test_proxy_sends_token_not_grant_id(self, sharing_mgr, monkeypatch):
        import httpx
        grant = sharing_mgr.create_grant("u-alice", "u-bob", "service", "svc-1")
        sharing_mgr.add_peer("ctrl-peer", "u-alice", "Peer", "10.0.0.9")
        sharing_mgr.mark_peer_online(
            "ctrl-peer", "10.0.0.9", 7380, "https://media.example.test"
        )
        captured = {}

        class FakeResponse:
            content = b"ok"
            status_code = 200

        class FakeClient:
            async def __aenter__(self):
                return self

            async def __aexit__(self, *args):
                return False

            async def request(self, method, url, content, headers):
                captured.update(method=method, url=url, headers=headers)
                return FakeResponse()

        monkeypatch.setattr(httpx, "AsyncClient", lambda **_kwargs: FakeClient())
        request = SimpleNamespace(method="GET", body=AsyncMock(return_value=b""))
        response = await sharing_mgr.proxy_to_shared_service(grant, request)

        assert response.status_code == 200
        assert "X-Ozma-Grant-Id" not in captured["headers"]
        token = captured["headers"]["X-Ozma-Grant-Token"]
        claims = sharing_mgr.verify_grant_token(token, "ctrl-peer")
        assert claims is not None
        assert claims["grant_id"] == grant.id
        assert captured["url"].endswith("/api/v1/services/proxy/svc-1")
        assert captured["url"].startswith("https://media.example.test/")

    async def test_proxy_fails_closed_when_token_cannot_be_issued(
        self, sharing_mgr, monkeypatch
    ):
        import httpx
        grant = sharing_mgr.create_grant("u-alice", "u-bob", "service", "svc-1")
        sharing_mgr.add_peer("ctrl-peer", "u-alice", "Peer", "10.0.0.9")
        sharing_mgr.revoke_grant(grant.id)

        def unexpected_client(**_kwargs):
            pytest.fail("proxy must not contact the peer without a valid token")

        monkeypatch.setattr(httpx, "AsyncClient", unexpected_client)
        request = SimpleNamespace(method="GET", body=AsyncMock(return_value=b""))
        response = await sharing_mgr.proxy_to_shared_service(grant, request)
        assert response.status_code == 502


class TestSharingAPI:
    def _app_and_manager(self, tmp_path, keypair):
        from api import build_app
        from auth import AuthConfig
        from scenarios import ScenarioManager
        from sharing import SharingManager
        from state import AppState
        from stream import StreamManager

        state = AppState()
        owners = {"node-alice": "u-alice", "node-bob": "u-bob"}
        manager = SharingManager(
            tmp_path / "shares.json",
            controller_id="ctrl-local",
            ownership_resolver=lambda _resource_type, resource_id: owners.get(resource_id),
        )
        app = build_app(
            state,
            ScenarioManager(tmp_path / "scenarios.json", state),
            streams=StreamManager(state, static_dir=tmp_path / "streams"),
            auth_config=AuthConfig(enabled=True),
            mesh_ca=SimpleNamespace(controller_keypair=keypair),
            sharing=manager,
        )
        return app, state, manager

    @pytest.fixture
    def keypair(self):
        from transport import IdentityKeyPair
        return IdentityKeyPair.generate()

    def test_verify_endpoint_rejects_missing_header(self, tmp_path, keypair):
        from fastapi.testclient import TestClient
        app, _state, _manager = self._app_and_manager(tmp_path, keypair)
        response = TestClient(app).post("/api/v1/shares/verify")
        assert response.status_code == 401

    def test_verify_endpoint_accepts_valid_token(self, tmp_path, keypair):
        from fastapi.testclient import TestClient
        app, _state, manager = self._app_and_manager(tmp_path, keypair)
        grant = manager.create_grant(
            "u-alice", "u-bob", "node", "node-alice", is_admin=True
        )
        token = manager.issue_grant_token(grant, audience="ctrl-local")
        response = TestClient(app).post(
            "/api/v1/shares/verify",
            headers={"X-Ozma-Grant-Token": token},
        )
        assert response.status_code == 200
        body = response.json()
        assert body["grant"]["grant_id"] == grant.id
        assert body["grant"]["resource_id"] == "node-alice"

    def test_verify_endpoint_accepts_bearer_token(self, tmp_path, keypair):
        from fastapi.testclient import TestClient
        app, _state, manager = self._app_and_manager(tmp_path, keypair)
        grant = manager.create_grant(
            "u-alice", "u-bob", "node", "node-alice", is_admin=True
        )
        token = manager.issue_grant_token(grant, audience="ctrl-local")
        response = TestClient(app).post(
            "/api/v1/shares/verify",
            headers={"Authorization": f"Bearer {token}"},
        )
        assert response.status_code == 200

    def test_verify_endpoint_rejects_wrong_audience(self, tmp_path, keypair):
        from fastapi.testclient import TestClient
        app, _state, manager = self._app_and_manager(tmp_path, keypair)
        grant = manager.create_grant(
            "u-alice", "u-bob", "node", "node-alice", is_admin=True
        )
        token = manager.issue_grant_token(grant, audience="ctrl-other")
        response = TestClient(app).post(
            "/api/v1/shares/verify",
            headers={"X-Ozma-Grant-Token": token},
        )
        assert response.status_code == 401

    def test_share_creation_denies_non_owner(self, tmp_path, keypair):
        from auth import create_jwt
        from fastapi.testclient import TestClient
        app, _state, _manager = self._app_and_manager(tmp_path, keypair)
        token = create_jwt(keypair, ["read", "write"], subject="u-alice")
        response = TestClient(app).post(
            "/api/v1/shares",
            headers={"Authorization": f"Bearer {token}"},
            json={
                "grantee_user_id": "u-bob",
                "resource_type": "node",
                "resource_id": "node-bob",
            },
        )
        assert response.status_code == 403

    def test_share_creation_allows_owner(self, tmp_path, keypair):
        from auth import create_jwt
        from fastapi.testclient import TestClient
        app, _state, _manager = self._app_and_manager(tmp_path, keypair)
        token = create_jwt(keypair, ["read", "write"], subject="u-alice")
        response = TestClient(app).post(
            "/api/v1/shares",
            headers={"Authorization": f"Bearer {token}"},
            json={
                "grantee_user_id": "u-bob",
                "resource_type": "node",
                "resource_id": "node-alice",
            },
        )
        assert response.status_code == 200
        assert response.json()["grantor_user_id"] == "u-alice"

    def test_service_proxy_requires_grant_token_on_mesh(self, tmp_path, keypair):
        from fastapi.testclient import TestClient
        app, _state, manager = self._app_and_manager(tmp_path, keypair)
        client = TestClient(app)
        missing = client.get("/api/v1/services/proxy/svc-1")
        assert missing.status_code == 401

        grant = manager.create_grant(
            "u-alice", "u-bob", "service", "svc-1", is_admin=True
        )
        valid = manager.issue_grant_token(grant, audience="ctrl-local")
        accepted = client.get(
            "/api/v1/services/proxy/svc-1",
            headers={"X-Ozma-Grant-Token": valid},
        )
        assert accepted.status_code != 401

        wrong = manager.issue_grant_token(
            manager.create_grant(
                "u-alice", "u-bob", "service", "svc-1", is_admin=True
            ),
            audience="ctrl-other",
        )
        rejected = client.get(
            "/api/v1/services/proxy/svc-1",
            headers={"X-Ozma-Grant-Token": wrong},
        )
        assert rejected.status_code == 401
