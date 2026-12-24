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


def _build_app(tmp_path: Path, *, auth_enabled: bool = False, keypair=None,
               media_workflow_runtime=None, wg=None):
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
        media_workflow_runtime=media_workflow_runtime,
        wg=wg,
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
    def test_wireguard_public_info_is_auth_exempt_but_peer_registration_is_not(
        self, tmp_path, keypair,
    ):
        from fastapi.testclient import TestClient

        wg = SimpleNamespace(get_info=lambda: {
            "controller_id": "controller-a",
            "public_key": "public-key-only",
            "endpoint": "192.0.2.1:51820",
            "overlay_ip": "10.201.0.1",
            "api_port": 7380,
        })
        client = TestClient(_build_app(
            tmp_path, auth_enabled=True, keypair=keypair, wg=wg,
        ))
        info = client.get("/api/v1/wg/info")
        assert info.status_code == 200
        assert info.json()["public_key"] == "public-key-only"
        assert client.post("/api/v1/wg/peer", json={
            "controller_id": "controller-b",
            "public_key": "other-public-key",
            "endpoint": "192.0.2.2:51820",
        }).status_code == 401

    def test_migration_collections_api_is_viewer_bound_and_paginated(
        self, tmp_path, keypair, monkeypatch,
    ):
        import hashlib
        from fastapi.testclient import TestClient
        from auth import create_jwt
        from media_index import MediaIndex

        app = _build_app(tmp_path, auth_enabled=True, keypair=keypair)
        index = MediaIndex(tmp_path / "media-index.sqlite")
        library_root = tmp_path / "library"
        library_root.mkdir()
        artwork_root = tmp_path / "artwork-store"
        artwork_root.mkdir(mode=0o700)
        artwork_root.chmod(0o700)
        artwork_bytes = b"\x89PNG\r\n\x1a\nfixture-artwork"
        artwork_digest = hashlib.sha256(artwork_bytes).hexdigest()
        artwork_relative = f"{artwork_digest[:2]}/{artwork_digest}.png"
        artwork_path = artwork_root / artwork_relative
        artwork_path.parent.mkdir(mode=0o700)
        artwork_path.write_bytes(artwork_bytes)
        monkeypatch.setenv("OZMA_MEDIA_ARTWORK_ROOT", str(artwork_root))
        index.record_migration_import(
            "55555555-5555-4555-8555-555555555555", "a" * 64,
            [{"provider_user_id": "66666666-6666-4666-8666-666666666666",
              "ozma_user_id": "77777777-7777-4777-8777-777777777777",
              "principal_scope": "viewer:user-1", "library_access": {
                  "enable_all_folders": False,
                  "enabled_folder_ids": ["12345678-1234-4234-8234-123456789abc"],
              }}], [],
            [{"principal_scope": "viewer:user-1", "provider_item_id": "jf-item",
              "title": "Arrival", "media_type": "movie", "release_year": 2016,
              "provider_ids": {"tmdb": "329865"}, "raw_reference": {"Id": "jf-item"},
              "source_revision": "r1", "observed_at": "2026-12-13T00:00:00+00:00"}],
            [{"principal_scope": "viewer:user-1", "root_id": "library",
              "local_root": str(library_root)}],
            [{"principal_scope": "viewer:user-1", "collection_id": "box-1",
              "title": "Arrival Set", "source_revision": "b" * 64,
              "raw_reference": {"Overview": "Collection", "ImageTags": {"Primary": "tag"}},
              "member_provider_item_ids": ["jf-item"]}],
            [{"principal_scope": "viewer:user-1", "entity_type": "item", "entity_id": "jf-item",
              "image_type": "Primary", "image_index": 0, "relative_path": artwork_relative,
              "content_type": "image/png", "size_bytes": len(artwork_bytes), "sha256": artwork_digest}],
        )
        app.state.media_catalog_runtime = (index, object(), "viewer:user-1", "user-1")
        client = TestClient(app)
        reader = _headers(_token(keypair, ["read"]))

        listed = client.get("/api/v1/media/catalog/collections?limit=1", headers=reader)
        assert listed.status_code == 200
        collection = listed.json()["collections"][0]
        assert collection["collection_id"] == "box-1"
        assert "member_provider_item_ids" not in collection
        assert "Path" not in collection["metadata"]

        page = client.get(
            "/api/v1/media/catalog/collections/box-1/members?offset=0&limit=1", headers=reader,
        )
        assert page.status_code == 200
        assert page.json()["collection"]["member_provider_item_ids"] == ["jf-item"]
        assert page.json()["collection"]["member_count"] == 1
        assert page.json()["collection"]["member_items"][0]["title"] == "Arrival"
        image = client.get(
            "/api/v1/media/catalog/artwork/item/jf-item/Primary/0", headers=reader,
        )
        assert image.status_code == 200
        assert image.content == artwork_bytes
        assert image.headers["content-type"] == "image/png"
        access = client.get("/api/v1/media/catalog/library-access", headers=reader)
        assert access.status_code == 200
        assert access.json()["access"]["enabled_folder_ids"] == ["12345678-1234-4234-8234-123456789abc"]

        stranger = _headers(create_jwt(keypair, ["read"], subject="user-2"))
        assert client.get("/api/v1/media/catalog/collections", headers=stranger).status_code == 403
        assert client.get(
            "/api/v1/media/catalog/artwork/item/jf-item/Primary/0", headers=stranger,
        ).status_code == 403
        assert client.get("/api/v1/media/catalog/library-access", headers=stranger).status_code == 403
        artwork_path.write_bytes(b"tampered")
        assert client.get(
            "/api/v1/media/catalog/artwork/item/jf-item/Primary/0", headers=reader,
        ).status_code == 503
        assert client.get(
            "/api/v1/media/catalog/collections/box-1/members?limit=1001", headers=reader,
        ).status_code == 422

    def test_ui_deep_link_serves_spa_shell_and_assets_without_api_auth(
        self, tmp_path, monkeypatch,
    ):
        from fastapi.testclient import TestClient
        import api as api_module

        ui_root = tmp_path / "controller" / "static" / "ui"
        assets = ui_root / "assets"
        assets.mkdir(parents=True)
        (ui_root / "index.html").write_text(
            '<!doctype html><html><head>'
            '<meta name="ozma-test-shell" content="clean-checkout">'
            '<script type="module" src="/ui/assets/app.js"></script>'
            '</head><body></body></html>',
            encoding="utf-8",
        )
        (assets / "app.js").write_text(
            "window.__ozmaShellFixture = true;\n", encoding="utf-8",
        )
        monkeypatch.setattr(
            api_module, "__file__", str(tmp_path / "controller" / "api.py"),
        )

        client = TestClient(_build_app(tmp_path, auth_enabled=True))
        response = client.get("/ui/media")
        assert response.status_code == 200
        assert "text/html" in response.headers["content-type"]
        assert b"ozma-test-shell" in response.content
        assert b"/ui/assets/" in response.content

        import re
        match = re.search(rb'\b(src|href)="(/ui/assets/[^\"]+)"', response.content)
        assert match is not None
        asset = client.get(match.group(2).decode())
        assert asset.status_code == 200
        assert asset.content == b"window.__ozmaShellFixture = true;\n"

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

    def test_catalog_metadata_corrections_are_write_scoped_scoped_and_revision_bound(
        self, tmp_path, keypair,
    ):
        from fastapi.testclient import TestClient
        from auth import create_jwt
        from media_index import MediaIndex, ProviderMediaItem

        app = _build_app(tmp_path, auth_enabled=True, keypair=keypair)
        index = MediaIndex(tmp_path / "media-index.sqlite")
        index.sync("jellyfin", "viewer:user-1", [ProviderMediaItem(
            provider="jellyfin", provider_item_id="jf-1", principal_scope="viewer:user-1",
            title="Arrival", media_type="movie", release_year=2016,
            provider_ids={"Tmdb": "329865"}, raw_reference={
                "Id": "jf-1", "Overview": "Provider text", "Genres": ["Drama"],
            }, source_revision="r1",
        )], cursor="c1", completed=True)
        app.state.media_catalog_runtime = (index, object(), "viewer:user-1", "user-1")
        client = TestClient(app)
        reader = _headers(_token(keypair, ["read"]))
        writer = _headers(_token(keypair, ["write"]))

        denied = client.put(
            "/api/v1/media/catalog/items/jellyfin/jf-1/metadata",
            json={"expected_source_revision": "r1", "overrides": {"Overview": "Corrected"}},
            headers=reader,
        )
        assert denied.status_code == 403

        updated = client.put(
            "/api/v1/media/catalog/items/jellyfin/jf-1/metadata",
            json={"expected_source_revision": "r1", "overrides": {"Overview": "Corrected"}},
            headers=writer,
        )
        assert updated.status_code == 200
        assert updated.json()["item"]["raw_reference"]["Overview"] == "Provider text"
        assert updated.json()["item"]["metadata"]["Overview"] == "Corrected"

        stale = client.put(
            "/api/v1/media/catalog/items/jellyfin/jf-1/metadata",
            json={"expected_source_revision": "r0", "overrides": {"Overview": "Stale"}},
            headers=writer,
        )
        assert stale.status_code == 409
        invalid = client.put(
            "/api/v1/media/catalog/items/jellyfin/jf-1/metadata",
            json={"expected_source_revision": "r1", "overrides": {"Path": "/private/file.mkv"}},
            headers=writer,
        )
        assert invalid.status_code == 422

        other_user = _headers(create_jwt(keypair, ["write"], subject="user-2"))
        isolated = client.put(
            "/api/v1/media/catalog/items/jellyfin/jf-1/metadata",
            json={"expected_source_revision": "r1", "overrides": {"Overview": "Cross-user"}},
            headers=other_user,
        )
        assert isolated.status_code == 403
        assert index.get_catalog_item("viewer:user-1", "jellyfin", "jf-1")["metadata"]["Overview"] == "Corrected"

    def test_native_catalog_identity_review_is_explicit_write_scoped_and_revision_bound(
        self, tmp_path, keypair,
    ):
        from fastapi.testclient import TestClient
        from auth import create_jwt
        from media_index import MediaIndex, ProviderMediaItem

        app = _build_app(tmp_path, auth_enabled=True, keypair=keypair)
        index = MediaIndex(tmp_path / "media-index.sqlite")
        index.sync("ozma-local", "viewer:user-1", [ProviderMediaItem(
            provider="ozma-local", provider_item_id="root0:Arrival.mp4",
            principal_scope="viewer:user-1", title="Arrival", media_type="movie",
            source_revision="bytes-r1", raw_reference={
                "root_index": 0, "relative_path": "Arrival.mp4",
            },
        )], cursor=None, completed=True, full_scan=True)
        index.sync("jellyfin", "viewer:user-1", [ProviderMediaItem(
            provider="jellyfin", provider_item_id="arrival-provider",
            principal_scope="viewer:user-1", title="Arrival provider edition", media_type="movie",
            source_revision="provider-r1", provider_ids={"tmdb": "329865"},
            raw_reference={"Id": "arrival-provider", "Path": "/private/media/Arrival.mkv"},
        )], cursor="candidate-1", completed=True)
        index.sync("jellyfin", "viewer:user-2", [ProviderMediaItem(
            provider="jellyfin", provider_item_id="private-arrival",
            principal_scope="viewer:user-2", title="Private Arrival", media_type="movie",
            source_revision="private-r1", provider_ids={"tmdb": "329865"},
            raw_reference={"Id": "private-arrival"},
        )], cursor="candidate-2", completed=True)
        app.state.media_catalog_runtime = (index, None, "viewer:user-1", "user-1")
        client = TestClient(app)
        body = {
            "expected_source_revision": "bytes-r1", "namespace": "tmdb", "external_id": "329865",
        }
        reader = client.put(
            "/api/v1/media/catalog/items/ozma-local/root0%3AArrival.mp4/identity",
            json=body, headers=_headers(_token(keypair, ["read"])),
        )
        assert reader.status_code == 403
        linked = client.put(
            "/api/v1/media/catalog/items/ozma-local/root0%3AArrival.mp4/identity",
            json=body, headers=_headers(_token(keypair, ["write"])),
        )
        assert linked.status_code == 200
        linked_item = linked.json()["item"]
        assert linked_item["media_identity"]["work_id"] == "movie:tmdb:329865"
        assert linked_item["media_identity"]["edition_id"].startswith("ozma-local:")
        assert linked_item["reviewed_identity"]["reviewed_by"] == "user-1"
        assert linked_item["provider_ids"] == {}

        candidates = client.get(
            "/api/v1/media/catalog/identity-candidates/movie/tmdb/329865",
            headers=_headers(_token(keypair, ["read"])),
        )
        assert candidates.status_code == 200
        candidate_rows = candidates.json()["items"]
        assert {(row["provider"], row["provider_item_id"]) for row in candidate_rows} == {
            ("jellyfin", "arrival-provider"), ("ozma-local", "root0:Arrival.mp4"),
        }
        assert all("raw_reference" not in row and "Path" not in row for row in candidate_rows)
        private_candidates = client.get(
            "/api/v1/media/catalog/identity-candidates/movie/tmdb/329865",
            headers=_headers(create_jwt(keypair, ["read"], subject="user-2")),
        )
        assert private_candidates.status_code == 403

        stale = client.put(
            "/api/v1/media/catalog/items/ozma-local/root0%3AArrival.mp4/identity",
            json={**body, "expected_source_revision": "old-bytes"},
            headers=_headers(_token(keypair, ["write"])),
        )
        assert stale.status_code == 409
        wrong_user = client.put(
            "/api/v1/media/catalog/items/ozma-local/root0%3AArrival.mp4/identity",
            json=body, headers=_headers(create_jwt(keypair, ["write"], subject="user-2")),
        )
        assert wrong_user.status_code == 403
        provider_item = client.put(
            "/api/v1/media/catalog/items/jellyfin/jf-1/identity",
            json=body, headers=_headers(_token(keypair, ["write"])),
        )
        assert provider_item.status_code == 422

    def test_placement_policy_api_is_user_bound_and_hides_operator_paths(
        self, tmp_path, keypair, monkeypatch,
    ):
        from fastapi.testclient import TestClient
        from auth import create_jwt
        from media_index import MediaIndex

        destination = tmp_path / "small-centre"
        staging = tmp_path / "staging"
        sources = tmp_path / "bulk"
        destination.mkdir()
        staging.mkdir()
        sources.mkdir()
        monkeypatch.setenv("OZMA_MEDIA_PLACEMENT_DESTINATION_ROOT", str(destination))
        monkeypatch.setenv("OZMA_MEDIA_PLACEMENT_STAGING_ROOT", str(staging))
        monkeypatch.setenv("OZMA_MEDIA_PLACEMENT_SOURCE_ROOTS", str(sources))
        monkeypatch.setenv("OZMA_MEDIA_PLACEMENT_CAPACITY_BYTES", "1000000")

        app = _build_app(tmp_path, auth_enabled=True, keypair=keypair)
        index = MediaIndex(tmp_path / "media-index.sqlite")
        app.state.media_catalog_runtime = (index, object(), "viewer:user-1", "user-1")
        client = TestClient(app)
        writer = _headers(_token(keypair, ["write"]))
        reader = _headers(_token(keypair, ["read"]))

        saved = client.put(
            "/api/v1/media/placement-policies/small-centre",
            json={
                "selected_series_provider_item_id": "jellyfin-series-1",
                "pinned_movie_work_ids": ["movie:tmdb:42"],
                "max_height": 1080,
                "required_audio_track_ids": ["audio:en"],
                "evict_out_of_policy": True,
            },
            headers=writer,
        )
        assert saved.status_code == 200
        assert saved.json()["revision"] == 1
        assert "destination_root" not in saved.json()["policy"]
        assert "staging_root" not in saved.json()["policy"]

        listed = client.get("/api/v1/media/placement-policies", headers=reader)
        assert listed.status_code == 200
        assert listed.json()["policies"][0]["policy"]["pinned_movie_work_ids"] == ["movie:tmdb:42"]
        assert listed.json()["policies"][0]["policy"]["evict_out_of_policy"] is True
        assert str(destination) not in listed.text

        updated = client.put(
            "/api/v1/media/placement-policies/small-centre",
            json={
                "expected_revision": 1,
                "selected_series_provider_item_id": "jellyfin-series-1",
                "pinned_movie_work_ids": [],
                "enabled": False,
            },
            headers=writer,
        )
        assert updated.status_code == 200 and updated.json()["revision"] == 2
        stale = client.put(
            "/api/v1/media/placement-policies/small-centre",
            json={
                "expected_revision": 1,
                "selected_series_provider_item_id": "jellyfin-series-1",
                "pinned_movie_work_ids": [],
            },
            headers=writer,
        )
        assert stale.status_code == 409
        optimization = client.put(
            "/api/v1/media/optimization-policies/av1-cache",
            json={"minimum_savings_fraction": 0.25, "minimum_mean_vmaf": 95, "max_jobs_per_run": 3},
            headers=writer,
        )
        assert optimization.status_code == 200
        assert optimization.json()["revision"] == 1
        assert "destination_root" not in optimization.json()["policy"]
        assert "allowed_source_roots" not in optimization.json()["policy"]
        listed_optimization = client.get("/api/v1/media/optimization-policies", headers=reader)
        assert listed_optimization.status_code == 200
        assert listed_optimization.json()["policies"][0]["policy"]["max_jobs_per_run"] == 3
        assert str(destination) not in listed_optimization.text
        updated_optimization = client.put(
            "/api/v1/media/optimization-policies/av1-cache",
            json={"expected_revision": 1, "enabled": False}, headers=writer,
        )
        assert updated_optimization.status_code == 200 and updated_optimization.json()["revision"] == 2
        stale_optimization = client.put(
            "/api/v1/media/optimization-policies/av1-cache",
            json={"expected_revision": 1, "enabled": True}, headers=writer,
        )
        assert stale_optimization.status_code == 409
        jobs = client.get("/api/v1/media/placement-jobs", headers=reader)
        assert jobs.status_code == 200 and jobs.json()["jobs"] == []
        read_cancel = client.post(
            "/api/v1/media/placement-jobs/unknown/cancel", headers=reader,
        )
        assert read_cancel.status_code == 403
        missing_cancel = client.post(
            "/api/v1/media/placement-jobs/unknown/cancel", headers=writer,
        )
        assert missing_cancel.status_code == 404
        other_user = _headers(create_jwt(keypair, ["read"], subject="user-2"))
        assert client.get("/api/v1/media/placement-policies", headers=other_user).status_code == 403
        assert client.get("/api/v1/media/optimization-policies", headers=other_user).status_code == 403
        assert client.get("/api/v1/media/placement-jobs", headers=other_user).status_code == 403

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
        # FastAPI 0.165+ wraps included routers in _IncludedRouter objects.
        # Collect all routes recursively to find nested GraphQL routes.
        paths = set()
        for route in app.routes:
            if hasattr(route, "path"):
                paths.add(route.path)
            if hasattr(route, "include_context"):
                router = route.include_context.included_router
                if hasattr(router, "routes"):
                    for subroute in router.routes:
                        if hasattr(subroute, "path"):
                            paths.add(subroute.path)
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


def test_media_workflow_api_is_owner_scoped_and_reports_unconfigured_dispatch(tmp_path, keypair, monkeypatch):
    from datetime import datetime, timedelta, timezone
    from fastapi.testclient import TestClient
    from tests.unit.controller.test_media_workflow import definition

    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(tmp_path / "media.sqlite"))
    app = _build_app(tmp_path, auth_enabled=True, keypair=keypair)
    workflow = definition().to_dict()
    workflow["principal_scope"] = "user:user-1"
    capture = next(step for step in workflow["steps"] if step["kind"] == "capture")
    capture["config"]["start_utc"] = (
        datetime.now(timezone.utc) + timedelta(hours=1)
    ).isoformat()
    create = {
        "workflow": workflow,
        "trigger_key": "api-qualification-1",
    }
    headers = _headers(_token(keypair, ["write", "read"]))
    from auth import create_jwt
    other = _headers(_token(keypair, ["read"]))
    other["Authorization"] = "Bearer " + create_jwt(keypair, ["read"], subject="user-2")
    with TestClient(app) as client:
        assert client.post("/api/v1/media/workflows/jobs", json=create).status_code == 401
        mismatched = {**create, "workflow": {**workflow, "principal_scope": "user:user-2"}}
        assert client.post(
            "/api/v1/media/workflows/jobs", json=mismatched,
            headers=headers,
        ).status_code == 422
        created = client.post("/api/v1/media/workflows/jobs", json=create, headers=headers)
        assert created.status_code == 202, created.text
        payload = created.json()
        job_id = payload["job"]["job_id"]
        assert payload["job"]["principal_scope"] == "user:user-1"
        assert payload["reservation"]["state"] == "scheduled"
        assert client.get(f"/api/v1/media/workflows/jobs/{job_id}", headers=headers).status_code == 200
        assert client.get(f"/api/v1/media/workflows/jobs/{job_id}", headers=other).status_code == 404
        assert client.post(f"/api/v1/media/workflows/jobs/{job_id}/dispatch", headers=headers).status_code == 503
        app.state.media_workflow_runtime = object()
        assert client.post(f"/api/v1/media/workflows/jobs/{job_id}/dispatch", headers=headers).status_code == 409
        second_create = {**create, "trigger_key": "api-qualification-2"}
        conflicted = client.post("/api/v1/media/workflows/jobs", json=second_create, headers=headers)
        assert conflicted.status_code == 202, conflicted.text
        assert conflicted.json()["reservation"]["state"] == "conflict"
        conflicted_job_id = conflicted.json()["job"]["job_id"]
        listing = client.get("/api/v1/media/workflows/jobs?state=planned", headers=headers)
        assert listing.status_code == 200
        assert {entry["job"]["job_id"] for entry in listing.json()["jobs"]} == {
            job_id, conflicted_job_id,
        }
        assert len(client.get("/api/v1/media/workflows/jobs", headers=other).json()["jobs"]) == 0
        assert client.get("/api/v1/media/workflows/jobs?state=unknown", headers=headers).status_code == 422
        assert client.post(
            f"/api/v1/media/workflows/jobs/{conflicted_job_id}/dispatch", headers=headers,
        ).status_code == 409
        cancelled = client.post(f"/api/v1/media/workflows/jobs/{job_id}/cancel", headers=headers)
        assert cancelled.status_code == 200
        assert cancelled.json()["job"]["state"] == "cancelled"
        reservation = conflicted.json()["reservation"]
        reconsidered = client.post(
            f"/api/v1/media/workflows/jobs/{conflicted_job_id}/reconsider",
            json={"expected_revision": reservation["revision"]}, headers=headers,
        )
        assert reconsidered.status_code == 200, reconsidered.text
        assert reconsidered.json()["reservation"]["state"] == "scheduled"


def test_media_workflow_scheduler_dispatches_due_tuner_job(tmp_path, keypair, monkeypatch):
    import time
    from datetime import datetime, timedelta, timezone
    from fastapi.testclient import TestClient
    from tests.unit.controller.test_media_workflow import FakeRuntime, definition

    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(tmp_path / "scheduled-media.sqlite"))
    app = _build_app(
        tmp_path, auth_enabled=True, keypair=keypair,
        media_workflow_runtime=FakeRuntime(),
    )
    workflow = definition().to_dict()
    workflow["principal_scope"] = "user:user-1"
    workflow["steps"][0]["config"]["start_utc"] = (
        datetime.now(timezone.utc) - timedelta(seconds=2)
    ).isoformat()
    headers = _headers(_token(keypair, ["write", "read"]))
    with TestClient(app) as client:
        response = client.post(
            "/api/v1/media/workflows/jobs",
            json={"workflow": workflow, "trigger_key": "scheduled-api-1"},
            headers=headers,
        )
        assert response.status_code == 202, response.text
        job_id = response.json()["job"]["job_id"]
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            status = client.get(f"/api/v1/media/workflows/jobs/{job_id}", headers=headers)
            if status.json()["job"]["state"] == "completed":
                break
            time.sleep(0.1)
        assert status.json()["job"]["state"] == "completed", status.json()
        assert status.json()["reservation"]["state"] == "completed"
