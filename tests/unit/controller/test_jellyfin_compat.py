# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Opt-in Jellyfin compatibility authentication remains confined to its API."""

import hashlib
import json
import sqlite3
import sys
import uuid
from contextlib import closing
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit


def test_compat_login_binding_persistence_revocation_and_api_isolation(tmp_path):
    from api import build_app
    from auth import AuthConfig
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from scenarios import ScenarioManager
    from state import AppState
    from stream import StreamManager
    from users import UserManager
    from fastapi.testclient import TestClient

    user_manager = UserManager(tmp_path / "users.json")
    user = user_manager.create_user("viewer", "Viewer", password="correct horse")
    db_path = tmp_path / "private" / "compat.sqlite3"
    runtime = JellyfinCompatibilityRuntime(
        user_manager=user_manager,
        database_path=db_path,
        token_ttl_seconds=3600,
    )
    assert db_path.stat().st_mode & 0o777 == 0o600

    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        streams=StreamManager(state, static_dir=tmp_path / "streams"),
        auth_config=AuthConfig(enabled=True),
        user_manager=user_manager,
        jellyfin_compat_runtime=runtime,
    )

    with TestClient(app) as client:
        public_info = client.get("/System/Info/Public")
        assert public_info.status_code == 200
        assert public_info.json()["Version"] == "10.10.7"
        assert client.get("/QuickConnect/Enabled").json() == {"Enabled": False}
        assert client.get("/users/public").json() == []
        assert client.get("/Branding/Configuration").status_code == 200
        assert client.get("/System/Info").status_code == 401
        assert runtime.is_protected_path(f"/videos/{uuid.uuid4()}/stream")
        assert client.get("/emby/System/Info/Public").status_code == 200
        assert client.get("/Users/Me").status_code == 401
        assert client.post(
            "/Users/AuthenticateByName", json={"Username": "viewer", "Pw": "wrong"}
        ).status_code == 401
        lower_case_login = client.post(
            "/Users/authenticatebyname",
            json={"Username": "viewer", "Pw": "correct horse"},
        )
        assert lower_case_login.status_code == 200
        assert client.post(
            "/Sessions/Logout",
            headers={"X-Emby-Token": lower_case_login.json()["AccessToken"]},
        ).status_code == 204

        login = client.post(
            "/emby/Users/AuthenticateByName",
            json={"Username": "viewer", "Pw": "correct horse"},
            headers={"X-Emby-Device-Id": "test-device"},
        )
        assert login.status_code == 200
        token = login.json()["AccessToken"]
        assert login.json()["User"]["Id"] == user.id
        assert login.json()["User"]["Policy"]["EnableVideoPlaybackTranscoding"] is True
        assert login.json()["User"]["Policy"]["EnableContentDeletion"] is False
        assert login.json()["User"]["Configuration"] == {
            "RememberAudioSelections": False,
            "RememberSubtitleSelections": False,
        }
        assert client.get("/Users/Me", headers={"X-Emby-Token": token}).json()["Id"] == user.id
        assert client.get("/System/Info", headers={"X-Emby-Token": token}).json()["Version"] == "10.10.7"
        assert client.post(
            "/Sessions/Capabilities/Full", json={"PlayableMediaTypes": "Video"},
            headers={"X-Emby-Token": token},
        ).status_code == 204
        preferences = client.get(
            "/DisplayPreferences/usersettings",
            params={"userId": user.id, "client": "emby"},
            headers={"X-Emby-Token": token},
        )
        assert preferences.status_code == 200
        assert preferences.json()["Id"] == "usersettings"
        assert client.get(
            "/DisplayPreferences/usersettings",
            params={"userId": str(uuid.uuid4()), "client": "emby"},
            headers={"X-Emby-Token": token},
        ).status_code == 404
        assert client.get("/System/Endpoint", headers={"X-Emby-Token": token}).json() == {
            "IsLocal": True, "IsInNetwork": True,
        }
        assert client.get("/SyncPlay/List", headers={"X-Emby-Token": token}).json() == []
        bitrate_sample = client.get(
            "/Playback/BitrateTest", params={"Size": 1_000},
            headers={"X-Emby-Token": token},
        )
        assert bitrate_sample.status_code == 200 and len(bitrate_sample.content) == 1_000
        assert client.get(
            "/Playback/BitrateTest", params={"Size": 5_000_001},
            headers={"X-Emby-Token": token},
        ).status_code == 400
        assert client.get(
            f"/Users/{uuid.uuid4()}", headers={"X-Emby-Token": token}
        ).status_code == 404

        restarted = JellyfinCompatibilityRuntime(
            user_manager=user_manager, database_path=db_path, token_ttl_seconds=3600,
        )
        assert restarted.authorize(token).id == user.id
        from jellyfin_compat import PlaybackSessionLimitError, PlaybackTicketLimitError

        session_ids = [
            restarted.create_playback_session(
                token, user.id, f"item-{ordinal}", "offer", "grant",
            )
            for ordinal in range(restarted.MAX_ACTIVE_SESSIONS_PER_USER)
        ]
        with pytest.raises(PlaybackSessionLimitError):
            restarted.create_playback_session(token, user.id, "overflow", "offer", "grant")
        assert restarted.stop_playback_session(session_ids[0], user.id, token)
        assert restarted.create_playback_session(
            token, user.id, "after-stop", "offer", "grant",
        )
        with closing(sqlite3.connect(db_path)) as connection, connection:
            persisted = connection.execute("SELECT token_hash FROM compat_tokens").fetchone()[0]
            connection.executemany(
                "INSERT INTO compat_stream_tickets(ticket_hash,token_hash,user_id,item_id,offer_id,grant_id,expires_at) "
                "VALUES(?,?,?,?,?,?,?)",
                [
                    (hashlib.sha256(f"ticket-{ordinal}".encode()).hexdigest(), persisted,
                     user.id, "item", "offer", "grant", 9_999_999_999)
                    for ordinal in range(restarted.MAX_ACTIVE_STREAM_TICKETS_PER_USER)
                ],
            )
        assert persisted != token
        with pytest.raises(PlaybackTicketLimitError):
            restarted.issue_stream_ticket(token, user.id, "overflow", "offer", "grant")
        with closing(sqlite3.connect(db_path)) as connection, connection:
            connection.execute("UPDATE compat_stream_tickets SET expires_at=0")
        stream_ticket = restarted.issue_stream_ticket(
            token, user.id, "after-expiry", "offer", "grant",
        )
        ticket_context = restarted.authorize_stream_ticket(stream_ticket, "after-expiry")
        assert ticket_context is not None
        assert restarted.stream_ticket_is_active(ticket_context, "after-expiry")
        with closing(sqlite3.connect(db_path)) as connection, connection:
            ticket_count = connection.execute("SELECT COUNT(*) FROM compat_stream_tickets").fetchone()[0]
        assert ticket_count == 1
        with closing(sqlite3.connect(db_path)) as connection, connection:
            connection.executemany(
                "INSERT INTO compat_tokens(token_hash,user_id,expires_at) VALUES(?,?,?)",
                [
                    (hashlib.sha256(f"active-token-{ordinal}".encode()).hexdigest(),
                     user.id, 9_999_999_999)
                    for ordinal in range(restarted.MAX_ACTIVE_TOKENS_PER_USER - 1)
                ],
            )
        full_login = client.post(
            "/Users/AuthenticateByName", json={"Username": "viewer", "Pw": "correct horse"},
        )
        assert full_login.status_code == 429
        assert full_login.headers["retry-after"] == "60"

        # A compatibility credential must never become a controller API token.
        assert client.get("/api/v1/status", headers={"X-Emby-Token": token}).status_code == 401
        assert client.post("/Sessions/Logout", headers={"X-Emby-Token": token}).status_code == 204
        assert client.get("/Users/Me", headers={"X-Emby-Token": token}).status_code == 401
        assert restarted.authorize_stream_ticket(stream_ticket, "after-expiry") is None
        assert not restarted.stream_ticket_is_active(ticket_context, "after-expiry")
        revoked_hash = hashlib.sha256(token.encode()).hexdigest()
        with closing(sqlite3.connect(db_path)) as connection, connection:
            active_sessions = connection.execute(
                "SELECT COUNT(*) FROM compat_sessions WHERE token_hash=? AND state!='stopped'",
                (revoked_hash,),
            ).fetchone()[0]
            live_tickets = connection.execute(
                "SELECT COUNT(*) FROM compat_stream_tickets WHERE token_hash=?",
                (revoked_hash,),
            ).fetchone()[0]
        assert active_sessions == 0
        assert live_tickets == 0


def test_compat_runtime_requires_normal_auth_and_named_user_manager(tmp_path):
    from api import build_app
    from auth import AuthConfig
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from scenarios import ScenarioManager
    from state import AppState

    runtime = JellyfinCompatibilityRuntime(
        user_manager=object(), database_path=tmp_path / "compat.sqlite3",
    )
    state = AppState()
    with pytest.raises(ValueError, match="enabled Ozma authentication"):
        build_app(
            state, ScenarioManager(tmp_path / "scenarios.json", state),
            auth_config=AuthConfig(enabled=False), jellyfin_compat_runtime=runtime,
        )


def test_scoped_catalog_views_items_search_artwork_and_stable_ids(tmp_path, monkeypatch):
    from api import build_app
    from auth import AuthConfig
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from media_index import MediaIndex, ProviderMediaItem
    from scenarios import ScenarioManager
    from state import AppState
    from stream import StreamManager
    from users import UserManager
    from fastapi.testclient import TestClient

    user_manager = UserManager(tmp_path / "users.json")
    user = user_manager.create_user("viewer", "Viewer", password="correct horse")
    runtime = JellyfinCompatibilityRuntime(
        user_manager=user_manager, database_path=tmp_path / "compat.sqlite3",
    )
    index = MediaIndex(tmp_path / "catalog.sqlite3")
    index.sync("jellyfin", "viewer-scope", [
        ProviderMediaItem(
            provider="jellyfin", provider_item_id="jf-secret-id", principal_scope="viewer-scope",
            title="Arrival", media_type="movie", source_revision="r1", release_year=2016,
            provider_ids={"tmdb": "329865"},
            raw_reference={"Overview": "Arrival synopsis", "Path": "/private/media.mkv"},
        ),
        ProviderMediaItem(
            provider="jellyfin", provider_item_id="jf-show-id", principal_scope="viewer-scope",
            title="Arrival Series", media_type="series", source_revision="r1",
            raw_reference={},
        ),
    ], cursor="snapshot-1", completed=True, full_scan=True)
    artwork_bytes = b"private-jpeg-artwork"
    artwork_digest = hashlib.sha256(artwork_bytes).hexdigest()
    artwork_root = tmp_path / "artwork"
    artwork_file = artwork_root / artwork_digest[:2] / f"{artwork_digest}.jpg"
    artwork_file.parent.mkdir(parents=True, mode=0o700)
    artwork_file.write_bytes(artwork_bytes)
    artwork_root.chmod(0o700)
    artwork_file.parent.chmod(0o700)

    def artwork_lookup(scope, entity_type, entity_id, image_type, image_index):
        if (scope, entity_type, entity_id, image_type, image_index) == (
            "viewer-scope", "item", "jf-secret-id", "Primary", 0,
        ):
            return {
                "relative_path": f"{artwork_digest[:2]}/{artwork_digest}.jpg",
                "content_type": "image/jpeg", "size_bytes": len(artwork_bytes),
                "sha256": artwork_digest,
            }
        return None

    index.get_migration_artwork = artwork_lookup
    monkeypatch.setenv("OZMA_MEDIA_ARTWORK_ROOT", str(artwork_root))
    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        streams=StreamManager(state, static_dir=tmp_path / "streams"),
        auth_config=AuthConfig(enabled=True),
        user_manager=user_manager,
        jellyfin_compat_runtime=runtime,
    )
    app.state.media_catalog_runtime = (index, None, "viewer-scope", user.id)

    with TestClient(app) as client:
        login = client.post(
            "/Users/AuthenticateByName", json={"Username": "viewer", "Pw": "correct horse"}
        )
        token = login.json()["AccessToken"]
        headers = {"X-Emby-Token": token}
        views = client.get(f"/Users/{user.id}/Views", headers=headers)
        assert views.status_code == 200
        assert len(views.json()["Items"]) == 2
        all_views = client.get("/UserViews", params={"userId": user.id}, headers=headers)
        assert all_views.status_code == 200 and all_views.json() == views.json()
        movie_view = next(row for row in views.json()["Items"] if row["CollectionType"] == "movies")

        latest = client.get("/Items/Latest", params={
            "userId": user.id, "parentId": movie_view["Id"], "limit": 16,
        }, headers=headers)
        assert latest.status_code == 200
        assert [row["Name"] for row in latest.json()] == ["Arrival"]
        assert client.get(f"/Items/{movie_view['Id']}", headers=headers).json()["Type"] == "CollectionFolder"
        filters = client.get("/Items/Filters", params={
            "userId": user.id, "parentId": movie_view["Id"],
        }, headers=headers)
        assert filters.status_code == 200 and filters.json()["Genres"] == []
        studios = client.get("/Studios", params={
            "userId": user.id, "parentId": movie_view["Id"],
        }, headers=headers)
        assert studios.status_code == 200 and studios.json() == []
        assert client.get("/Shows/NextUp", params={"userId": user.id}, headers=headers).json() == []

        listing = client.get(
            f"/Users/{user.id}/Items",
            params={"ParentId": movie_view["Id"], "Limit": 10}, headers=headers,
        )
        assert listing.status_code == 200
        assert listing.json()["TotalRecordCount"] == 1
        movie = listing.json()["Items"][0]
        assert movie["Name"] == "Arrival"
        assert movie["Type"] == "Movie"
        assert movie["ProductionYear"] == 2016
        assert movie["Overview"] == "Arrival synopsis"
        assert movie["CanPlay"] is False and movie["MediaSourceCount"] == 0
        assert movie["ImageTags"]["Primary"] == artwork_digest
        assert "Path" not in movie and "MediaSources" not in movie
        assert "jf-secret-id" not in movie

        image_response = client.get(
            f"/Items/{movie['Id']}/Images/Primary", headers=headers,
        )
        assert image_response.status_code == 200
        assert image_response.content == artwork_bytes
        assert image_response.headers["etag"] == f'"{artwork_digest}"'

        item_detail = client.get(f"/Items/{movie['Id']}", headers=headers)
        assert item_detail.status_code == 200
        assert item_detail.json()["Id"] == movie["Id"]
        assert client.get(
            f"/Users/{user.id}/Items/{movie['Id']}/Intros", headers=headers,
        ).json() == {"Items": []}
        ancestors = client.get(
            f"/Items/{movie['Id']}/Ancestors", params={"userId": user.id}, headers=headers,
        )
        assert ancestors.status_code == 200
        assert ancestors.json()[0]["Id"] == movie_view["Id"]
        assert client.get(
            f"/Items/{movie['Id']}/Similar", params={"userId": user.id}, headers=headers,
        ).json() == {"Items": [], "TotalRecordCount": 0}
        assert client.get(
            f"/Items/{movie['Id']}/Collections", params={"userId": user.id}, headers=headers,
        ).json() == []
        assert runtime.compat_item_id(
            str(uuid.uuid4()), "viewer-scope", "jellyfin", "jf-secret-id",
        ) != movie["Id"]
        search = client.get(
            f"/Users/{user.id}/Items", params={"SearchTerm": "Arrival", "Limit": 10},
            headers=headers,
        )
        assert search.status_code == 200
        assert {row["Name"] for row in search.json()["Items"]} == {"Arrival", "Arrival Series"}
        index.sync("jellyfin", "viewer-scope", [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-secret-id", principal_scope="viewer-scope",
                title="Arrival", media_type="movie", source_revision="r2", release_year=2016,
                provider_ids={"tmdb": "329865"}, raw_reference={"Overview": "Updated synopsis"},
            ),
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-show-id", principal_scope="viewer-scope",
                title="Arrival Series", media_type="series", source_revision="r2", raw_reference={},
            ),
        ], cursor="snapshot-2", completed=True, full_scan=True)
        refreshed = client.get(
            f"/Users/{user.id}/Items", params={"ParentId": movie_view["Id"], "Limit": 10},
            headers=headers,
        )
        assert refreshed.json()["Items"][0]["Id"] == movie["Id"]
        assert client.post("/Sessions/Logout", headers=headers).status_code == 204
        replacement_login = client.post(
            "/Users/AuthenticateByName", json={
                "Username": "viewer", "Pw": "correct horse",
            },
        )
        assert replacement_login.status_code == 200
        replacement_token = replacement_login.json()["AccessToken"]
        assert replacement_token != token
        replacement_headers = {"X-Emby-Token": replacement_token}
        rotated_items = client.get(
            f"/Users/{user.id}/Items",
            params={"ParentId": movie_view["Id"], "Limit": 10},
            headers=replacement_headers,
        )
        assert rotated_items.status_code == 200
        assert rotated_items.json()["Items"][0]["Id"] == movie["Id"]
        assert client.get("/Users/Me", headers=headers).status_code == 401
        assert client.get(
            f"/Items/{movie['Id']}", headers=replacement_headers,
        ).json()["Id"] == movie["Id"]
        assert client.get(
            f"/Users/{uuid.uuid4()}/Views", headers=replacement_headers,
        ).status_code == 404


@pytest.mark.parametrize("provider", ["jellyfin", "ozma-local"])
def test_compat_direct_play_uses_fresh_offer_ticket_ranges_and_live_grant(
    tmp_path, monkeypatch, provider,
):
    from api import build_app
    from auth import AuthConfig
    from delivery_offers import (
        DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness,
    )
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from jellyfin_auth import jellyfin_authorization_header
    from media_index import MediaIndex, ProviderMediaItem
    from routing.formats import AudioFormat, MediaPresentationFormat, SubtitleFormat, VideoFormat
    from scenarios import ScenarioManager
    from state import AppState
    from stream import StreamManager
    from users import UserManager
    from fastapi.testclient import TestClient

    user_manager = UserManager(tmp_path / "users.json")
    user = user_manager.create_user("viewer", "Viewer", password="correct horse")
    runtime = JellyfinCompatibilityRuntime(
        user_manager=user_manager, database_path=tmp_path / "compat.sqlite3",
    )
    index = MediaIndex(tmp_path / "catalog.sqlite3")
    provider_item_id = "a" * 32
    raw_reference = (
        {"root_index": 0, "relative_path": "arrival.mp4"}
        if provider == "ozma-local"
        else {
            "Name": "Arrival", "RunTimeTicks": 100_000_000,
            "UserData": {"Played": False, "PlaybackPositionTicks": 5_000_000},
        }
    )
    index.sync(provider, "viewer-scope", [ProviderMediaItem(
        provider=provider, provider_item_id=provider_item_id, principal_scope="viewer-scope",
        title="Arrival", media_type="movie", source_revision="source-r1",
        provider_ids={"tmdb": "329865"}, raw_reference=raw_reference,
    )], cursor="snapshot-1", completed=True, full_scan=True)
    catalog_item = index.get_catalog_item("viewer-scope", provider, provider_item_id)
    media_id = runtime.compat_item_id(user.id, "viewer-scope", provider, provider_item_id)

    source_root = tmp_path / "media"
    source_root.mkdir(mode=0o700)
    media_path = source_root / "arrival.mp4"
    media_path.write_bytes(b"0123456789" * 20_000)
    content_digest = hashlib.sha256(media_path.read_bytes()).hexdigest()
    path_digest = hashlib.sha256(str(media_path.resolve()).encode()).hexdigest()
    monkeypatch.setenv("OZMA_MEDIA_SOURCE_ROOTS", json.dumps([str(source_root)]))
    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="source-r1",
        observed_at=now, reference="qualified-local-source", provider_item_id=provider_item_id,
        content_sha256=content_digest, destination_path_sha256=path_digest,
    )
    offer = DeliveryOffer(
        offer_id=f"compat-offer-{provider}", work_id=catalog_item["media_identity"]["work_id"],
        edition_id=catalog_item["media_identity"]["edition_id"], rendition_id="source",
        provider=provider, provider_item_id=provider_item_id, principal_scope="viewer-scope",
        source_revision="source-r1", readiness=OfferReadiness.ready, observed_at=now,
        width=640, height=360, video_codec="h264", verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="compat-grant-1", offer_id=offer.offer_id,
        principal_scope="viewer-scope", permissions=frozenset({"playback.read"}),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)

    class LocalAdapter:
        async def resolve_local_item_path(self, *, item_id, allowed_roots):
            assert item_id == provider_item_id
            assert source_root in allowed_roots
            return media_path

    presentation = MediaPresentationFormat(
        container="mov,mp4,m4a,3gp,3g2,mj2", duration_ms=10_000,
        video=VideoFormat(codec="h264", width=640, height=360, hdr=False),
        audio_tracks=[AudioFormat(
            codec="aac", stream_index=1, channels=2, language="Japanese", role="Commentary",
        )],
        subtitle_tracks=[SubtitleFormat(
            codec="mov_text", kind="text", stream_index=2, language="English", default=True,
        ), SubtitleFormat(
            codec="subrip", kind="text", stream_index=3, language="English",
            role="SDH", forced=False, hearing_impaired=True, default=False,
        )],
    )
    import routing.probe
    monkeypatch.setattr(routing.probe, "probe_local_file", lambda _path: presentation)
    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        streams=StreamManager(state, static_dir=tmp_path / "streams"),
        auth_config=AuthConfig(enabled=True), user_manager=user_manager,
        jellyfin_compat_runtime=runtime,
    )
    app.state.media_catalog_runtime = (index, LocalAdapter(), "viewer-scope", user.id)
    device_profile = {"DirectPlayProfiles": [{
        "Type": "Video", "Container": "mp4", "VideoCodec": "h264", "AudioCodec": "aac",
    }]}
    with TestClient(app) as client:
        login = client.post(
            "/Users/AuthenticateByName", json={"Username": "viewer", "Pw": "correct horse"}
        )
        headers = {"X-Emby-Token": login.json()["AccessToken"]}
        item_state = client.get(f"/Items/{media_id}", headers=headers).json()["UserData"]
        if provider == "jellyfin":
            assert item_state["PlaybackPositionTicks"] == 5_000_000
        else:
            assert item_state == {}
        playable_item = client.get(f"/Items/{media_id}", headers=headers).json()
        assert playable_item["CanPlay"] is True and playable_item["MediaSourceCount"] == 1
        playback = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": user.id, "DeviceProfile": device_profile}, headers=headers,
        )
        assert playback.status_code == 200
        malformed_user_ids = (
            "not-a-uuid",
            "00000000-0000-0000-8000-000000000001",
            "00000000-0000-4000-0000-000000000002",
            "g0000000-0000-4000-8000-000000000099",
            "ffffffff-ffff-4fff-8fff-ffffffffffff",
        )
        for credential_headers in (
            headers,
            {"Authorization": jellyfin_authorization_header(headers["X-Emby-Token"])},
        ):
            for invalid_user_id in malformed_user_ids:
                malformed_playback = client.post(
                    f"/Items/{media_id}/PlaybackInfo",
                    json={"UserId": invalid_user_id, "DeviceProfile": device_profile},
                    headers=credential_headers,
                )
                assert malformed_playback.status_code == 404
        media_source = playback.json()["MediaSources"][0]
        projected_tracks = {stream["Index"]: stream for stream in media_source["MediaStreams"]}
        assert projected_tracks[1]["DisplayTitle"] == "Japanese - Commentary - aac"
        assert projected_tracks[2]["DisplayTitle"] == "English - mov_text"
        assert projected_tracks[2]["IsDefault"] is True
        assert "IsForced" not in projected_tracks[2]
        assert "IsHearingImpaired" not in projected_tracks[2]
        assert projected_tracks[3]["DisplayTitle"] == "English - SDH - subrip"
        assert projected_tracks[3]["IsHearingImpaired"] is True
        assert projected_tracks[3]["IsForced"] is False
        assert "IsDefault" not in projected_tracks[1]
        assert media_source["SupportsDirectPlay"] is True
        assert media_source["StreamUrl"] == media_source["DirectStreamUrl"]
        url = urlsplit(media_source["DirectStreamUrl"])
        session_id = playback.json()["PlaySessionId"]
        assert parse_qs(url.query)["PlaySessionId"] == [session_id]
        native_url = urlsplit(media_source["Path"])
        assert native_url.scheme == "http" and native_url.netloc == "testserver"
        assert native_url.path == url.path
        assert parse_qs(native_url.query)["PlaySessionId"] == [session_id]
        assert media_source["Protocol"] == "Http"
        assert media_source["RequiredHttpHeaders"] == []
        assert headers["X-Emby-Token"] not in url.query
        assert "api_key=" in url.query
        stream_ticket = dict(part.split("=", 1) for part in url.query.split("&"))["api_key"]
        assert client.get("/api/v1/status", params={"api_key": stream_ticket}).status_code == 401
        ranged = client.get(url.path + "?" + url.query, headers={"Range": "bytes=10-19"})
        assert ranged.status_code == 206
        assert ranged.content == b"0123456789"
        assert ranged.headers["content-range"] == "bytes 10-19/200000"
        # Jellyfin Media Player declares Video support with empty container and
        # codec selectors, plus a default rule excluding Dolby Vision.
        jmp_profile = {
            "DirectPlayProfiles": [{"Type": "Video"}],
            "CodecProfiles": [{"Type": "Video", "Conditions": [{
                "Condition": "NotEquals", "Property": "VideoRangeType", "Value": "DOVI",
            }]}],
        }
        jmp_playback = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": user.id, "DeviceProfile": jmp_profile}, headers=headers,
        )
        assert jmp_playback.status_code == 200
        assert len(jmp_playback.json()["MediaSources"]) == 1
        jmp_stopped = client.post("/Sessions/Playing/Stopped", json={
            "ItemId": media_id, "PlaySessionId": jmp_playback.json()["PlaySessionId"],
            "PositionTicks": 0, "IsPaused": False,
        }, headers=headers)
        assert jmp_stopped.status_code == 204

        dolby_vision_presentation = MediaPresentationFormat(
            container="mov,mp4,m4a,3gp,3g2,mj2", duration_ms=10_000,
            video=VideoFormat(
                codec="h264", width=640, height=360, hdr=True,
                hdr_format="dolby_vision",
            ),
            audio_tracks=[AudioFormat(codec="aac", stream_index=1, channels=2)],
        )
        monkeypatch.setattr(
            routing.probe, "probe_local_file", lambda _path: dolby_vision_presentation,
        )
        blocked_jmp_profile = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": user.id, "DeviceProfile": jmp_profile}, headers=headers,
        )
        assert blocked_jmp_profile.status_code == 200
        assert blocked_jmp_profile.json()["MediaSources"] == []

        # The compatibility HLS route accepts only an explicitly advertised
        # HLS H.264/AAC path and keeps every playlist/segment behind its scoped
        # playback ticket. The configured encoder index reaches the packager.
        import media_hls
        from types import SimpleNamespace
        hls_root = tmp_path / "hls"
        hls_root.mkdir(mode=0o700)
        hls_root.chmod(0o700)
        monkeypatch.setenv("OZMA_MEDIA_HLS_ROOT", str(hls_root))
        encoder_calls = []
        monkeypatch.setattr(media_hls, "configured_hls_video_encoder", lambda: ("h264_nvenc", 0))

        def fake_package(_source, *, package_id, video_encoder, gpu_index, **_kwargs):
            encoder_calls.append((video_encoder, gpu_index))
            package_root = hls_root / package_id
            package_root.mkdir(mode=0o700)
            (package_root / "720p").mkdir(mode=0o700)
            (package_root / "master.m3u8").write_text("#EXTM3U\n720p/index.m3u8\n")
            (package_root / "720p" / "index.m3u8").write_text("#EXTM3U\nsegment_00000.ts\n")
            (package_root / "720p" / "segment_00000.ts").write_bytes(b"transcoded-segment")
            for path in (package_root / "master.m3u8", package_root / "720p" / "index.m3u8", package_root / "720p" / "segment_00000.ts"):
                path.chmod(0o600)
            return SimpleNamespace(
                total_bytes=100, audio_stream_index=1, audio_language="Japanese",
                subtitle_stream_index=None, subtitle_language=None, subtitle_kind=None,
            )

        monkeypatch.setattr(media_hls, "package_hls_vod", fake_package)
        hls_profile = {
            "DirectPlayProfiles": [{
                "Type": "Video", "Container": "mp4", "VideoCodec": "hevc", "AudioCodec": "aac",
            }],
            "TranscodingProfiles": [{
                "Type": "Video", "Protocol": "hls", "VideoCodec": "h264", "AudioCodec": "aac",
            }],
        }
        hls_playback = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": user.id, "DeviceProfile": hls_profile}, headers=headers,
        )
        assert hls_playback.status_code == 200
        assert hls_playback.json()["MediaSources"], hls_playback.json()
        hls_source = hls_playback.json()["MediaSources"][0]
        assert hls_source["SupportsDirectPlay"] is False
        assert hls_source["SupportsTranscoding"] is True
        assert encoder_calls == [("h264_nvenc", 0)]
        hls_url = urlsplit(hls_source["StreamUrl"])
        assert hls_url.scheme == "http" and hls_url.netloc == "testserver"
        master = client.get(hls_url.path + "?" + hls_url.query)
        assert master.status_code == 200 and "720p/index.m3u8?api_key=" in master.text
        variant_url = master.text.splitlines()[-1]
        variant = client.get(variant_url)
        assert variant.status_code == 200 and "segment_00000.ts?api_key=" in variant.text
        segment = client.get(variant.text.splitlines()[-1])
        assert segment.status_code == 200 and segment.content == b"transcoded-segment"
        segment_url = variant.text.splitlines()[-1]
        package_root = next(path for path in hls_root.iterdir() if path.is_dir())
        segment_path = package_root / "720p" / "segment_00000.ts"
        outside_segment = tmp_path / "outside-segment.ts"
        outside_segment.write_bytes(b"outside package sentinel")
        original_segment = segment_path.with_name("segment_00000.ts.original")
        segment_path.replace(original_segment)
        segment_path.symlink_to(outside_segment)
        try:
            escaped_segment = client.get(segment_url)
            assert escaped_segment.status_code == 404
            assert b"outside package sentinel" not in escaped_segment.content
        finally:
            segment_path.unlink()
            original_segment.replace(segment_path)
        restored_segment = client.get(segment_url)
        assert restored_segment.status_code == 200
        assert restored_segment.content == segment.content
        original_package = package_root.with_name(package_root.name + ".original")
        outside_package = tmp_path / "outside-package"
        outside_segment = outside_package / "720p" / "segment_00000.ts"
        outside_segment.parent.mkdir(parents=True)
        outside_segment.write_bytes(b"outside package root sentinel")
        package_root.replace(original_package)
        package_root.symlink_to(outside_package, target_is_directory=True)
        try:
            escaped_package = client.get(segment_url)
            assert escaped_package.status_code == 404
            assert b"outside package root sentinel" not in escaped_package.content
        finally:
            package_root.unlink()
            original_package.replace(package_root)
            outside_segment.unlink()
            outside_segment.parent.rmdir()
            outside_package.rmdir()
        restored_package_segment = client.get(segment_url)
        assert restored_package_segment.status_code == 200
        assert restored_package_segment.content == segment.content
        denied_segment = client.get(variant.text.splitlines()[-1].replace("api_key=", "api_key=wrong"))
        assert denied_segment.status_code == 401
        hls_stopped = client.post("/Sessions/Playing/Stopped", json={
            "ItemId": media_id, "PlaySessionId": hls_playback.json()["PlaySessionId"],
        }, headers=headers)
        assert hls_stopped.status_code == 204
        assert not list(hls_root.iterdir())

        def fail_with_gpu_memory_error(*_args, **_kwargs):
            raise media_hls.HlsPackagingError(
                "NVIDIA HLS encoding could not initialize; GPU memory or driver resources may be unavailable.",
                code="NVENC_UNAVAILABLE",
            )

        monkeypatch.setattr(media_hls, "package_hls_vod", fail_with_gpu_memory_error)
        unavailable_hls = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": user.id, "DeviceProfile": hls_profile}, headers=headers,
        )
        assert unavailable_hls.status_code == 503
        assert "GPU 0" in unavailable_hls.json()["detail"]
        assert "memory or driver resources may be unavailable" in unavailable_hls.json()["detail"]
        assert not list(hls_root.iterdir())
        monkeypatch.setattr(routing.probe, "probe_local_file", lambda _path: presentation)

        for ordinal in range(runtime.MAX_ACTIVE_SESSIONS_PER_USER - 1):
            runtime.create_playback_session(
                headers["X-Emby-Token"], user.id, f"held-{ordinal}",
                offer.offer_id, grant.grant_id,
            )
        limited_playback = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": user.id, "DeviceProfile": device_profile}, headers=headers,
        )
        assert limited_playback.status_code == 429
        assert limited_playback.headers["retry-after"] == "60"
        session_event = {
            "ItemId": media_id, "PlaySessionId": session_id,
            "PositionTicks": 100_000, "IsPaused": False,
        }
        started = client.post("/Sessions/Playing", json=session_event, headers=headers)
        assert started.status_code == 204
        progress = client.post("/Sessions/Playing/Progress", json={
            **session_event, "PositionTicks": 2_000_000,
        }, headers=headers)
        assert progress.status_code == 204
        assert progress.headers["x-ozma-progress-mode"] == "provider-read-only"
        active = client.get("/Sessions", headers=headers)
        assert active.status_code == 200 and len(active.json()) == 1
        assert active.json()[0]["PlayState"]["PositionTicks"] == 2_000_000
        provider_data = client.get(f"/UserItems/{media_id}/UserData", headers=headers)
        assert provider_data.status_code == 200
        assert provider_data.headers["x-ozma-progress-mode"] == "provider-read-only"
        if provider == "jellyfin":
            assert provider_data.json()["PlaybackPositionTicks"] == 5_000_000
        else:
            assert provider_data.json() == {}
        incompatible = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": user.id, "DeviceProfile": {
                "DirectPlayProfiles": [{
                    "Type": "Video", "Container": "mp4", "VideoCodec": "hevc", "AudioCodec": "aac",
                }],
            }}, headers=headers,
        )
        assert incompatible.status_code == 200
        assert incompatible.json()["MediaSources"] == []
        index.revoke_offer_grant("viewer-scope", grant.grant_id)
        blocked_progress = client.post("/Sessions/Playing/Progress", json={
            **session_event, "PositionTicks": 3_000_000,
        }, headers=headers)
        assert blocked_progress.status_code == 403
        stopped = client.post("/Sessions/Playing/Stopped", json=session_event, headers=headers)
        assert stopped.status_code == 204
        assert client.get("/Sessions", headers=headers).json() == []
        wrong_item = client.get(
            f"/Videos/{uuid.uuid4()}/stream?{url.query}", headers={"Range": "bytes=0-9"},
        )
        assert wrong_item.status_code == 401

        revoked = client.get(url.path + "?" + url.query, headers={"Range": "bytes=0-9"})
        assert revoked.status_code == 403

        # Re-enable the fixture grant and revoke the login while a response is
        # streaming. The next 64 KiB boundary must stop media bytes.
        logout_grant = OfferGrant(
            grant_id="compat-grant-logout", offer_id=offer.offer_id,
            principal_scope="viewer-scope", permissions=frozenset({"playback.read"}),
        )
        index.put_offer_grant(logout_grant)
        active_playback = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": user.id, "DeviceProfile": device_profile}, headers=headers,
        )
        assert active_playback.status_code == 200
        active_source = active_playback.json()["MediaSources"][0]
        active_url = urlsplit(active_source["DirectStreamUrl"])
        active_ticket = parse_qs(active_url.query)["api_key"][0]
        active_ticket_context = runtime.authorize_stream_ticket(active_ticket, media_id)
        assert active_ticket_context is not None
        assert runtime.stream_ticket_is_active(active_ticket_context, media_id)
        import jellyfin_compat
        real_pread = jellyfin_compat.os.pread
        read_offsets = []

        def revoke_after_first_chunk(descriptor, size, offset):
            block = real_pread(descriptor, size, offset)
            read_offsets.append(offset)
            if offset == 0:
                logout = client.post("/Sessions/Logout", headers=headers)
                assert logout.status_code == 204
            return block

        monkeypatch.setattr(jellyfin_compat.os, "pread", revoke_after_first_chunk)
        interrupted = client.get(
            active_url.path + "?" + active_url.query,
            headers={"Range": "bytes=0-199999"},
        )
        assert interrupted.status_code == 206
        assert read_offsets == [0]
        assert runtime.authorize_stream_ticket(active_ticket, media_id) is None
        interrupted_session = runtime.playback_session(
            active_playback.json()["PlaySessionId"], user.id, headers["X-Emby-Token"],
        )
        assert interrupted_session is not None
        assert interrupted_session["state"] == "stopped"
        assert client.get("/Users/Me", headers=headers).status_code == 401
        monkeypatch.setattr(jellyfin_compat.os, "pread", real_pread)
