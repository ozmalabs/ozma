# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Qualify MEDIA-STORAGE-LEASES compatibility state across a store reopen.

These tests use a real temporary JellyfinCompatibilityRuntime SQLite file and a
private temporary HLS package root.  They exercise the supported controller
routes and runtime methods; they do not claim production storage fencing or
cross-owner hand-off.
"""

from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import json
import logging
from pathlib import Path
import shutil
import sqlite3
import sys
import time
from types import SimpleNamespace
from urllib.parse import parse_qs, urlsplit
import uuid

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit


def _text_contains_secret(text: str, secrets: list[str]) -> bool:
    return any(secret and secret in text for secret in secrets)


def _sqlite_contains_secret(database_path: Path, secrets: list[str]) -> bool:
    """Check SQLite bytes, WAL/sidecars, and decoded cell values for raw secrets."""
    encoded = [secret.encode("utf-8") for secret in secrets if secret]
    candidates = [database_path]
    for suffix in ("-wal", "-shm", "-journal"):
        sidecar = database_path.with_name(database_path.name + suffix)
        if sidecar.exists():
            candidates.append(sidecar)
    for candidate in candidates:
        if candidate.exists():
            payload = candidate.read_bytes()
            if any(secret in payload for secret in encoded):
                return True
    with sqlite3.connect(database_path) as connection:
        tables = [
            row[0] for row in connection.execute(
                "SELECT name FROM sqlite_master WHERE type='table'"
            )
        ]
        for table in tables:
            quoted = table.replace('"', '""')
            for row in connection.execute(f'SELECT * FROM "{quoted}"'):
                for value in row:
                    if isinstance(value, bytes):
                        encoded_value = value
                    elif isinstance(value, str):
                        encoded_value = value.encode("utf-8")
                    else:
                        encoded_value = str(value).encode("utf-8")
                    if any(secret in encoded_value for secret in encoded):
                        return True
    return False


def _token_hash(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def test_compat_store_reopen_preserves_credentials_tickets_sessions_hls_and_recovers_missing_package(
    tmp_path, monkeypatch, caplog,
):
    from api import build_app
    from auth import AuthConfig
    from delivery_offers import (
        DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness,
    )
    from fastapi.testclient import TestClient
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from media_index import MediaIndex, ProviderMediaItem
    from routing.formats import AudioFormat, MediaPresentationFormat, VideoFormat
    from scenarios import ScenarioManager
    from state import AppState
    from stream import StreamManager
    from users import UserManager
    import media_hls
    import routing.probe

    for name in (
        "OZMA_MEDIA_INDEX_PATH", "OZMA_MEDIA_PRINCIPAL_SCOPE",
        "OZMA_MEDIA_PRINCIPAL_USER_ID", "OZMA_MEDIA_SOURCE_ROOTS",
        "OZMA_MEDIA_HLS_ROOT", "OZMA_MEDIA_HLS_GPU_INDEX",
    ):
        monkeypatch.delenv(name, raising=False)
    caplog.set_level(logging.DEBUG, logger="ozma")

    alice_password = "correct horse"
    bob_password = "battery staple"
    user_manager = UserManager(tmp_path / "users.json")
    alice = user_manager.create_user("alice", "Alice", password=alice_password)
    bob = user_manager.create_user("bob", "Bob", password=bob_password)

    database_path = tmp_path / "private" / "compat.sqlite3"
    runtime = JellyfinCompatibilityRuntime(
        user_manager=user_manager,
        database_path=database_path,
        token_ttl_seconds=3600,
    )
    assert (database_path.stat().st_mode & 0o777) == 0o600
    assert database_path.is_symlink() is False

    index_path = tmp_path / "catalog.sqlite3"
    index = MediaIndex(index_path)
    principal_scope = "viewer-scope"
    provider_item_id = "b" * 32
    index.sync(
        "ozma-local",
        principal_scope,
        [ProviderMediaItem(
            provider="ozma-local",
            provider_item_id=provider_item_id,
            principal_scope=principal_scope,
            title="Arrival",
            media_type="movie",
            source_revision="source-r1",
            provider_ids={"tmdb": "329865"},
            raw_reference={"root_index": 0, "relative_path": "arrival.mp4"},
        )],
        cursor="snapshot-1",
        completed=True,
        full_scan=True,
    )
    catalog_item = index.get_catalog_item(principal_scope, "ozma-local", provider_item_id)
    assert catalog_item is not None
    media_id = runtime.compat_item_id(
        alice.id, principal_scope, "ozma-local", provider_item_id,
    )

    source_root = tmp_path / "media"
    source_root.mkdir(mode=0o700)
    media_path = source_root / "arrival.mp4"
    media_path.write_bytes(b"0123456789" * 20_000)
    media_path.chmod(0o600)
    content_digest = hashlib.sha256(media_path.read_bytes()).hexdigest()
    path_digest = hashlib.sha256(str(media_path.resolve()).encode()).hexdigest()
    monkeypatch.setenv("OZMA_MEDIA_SOURCE_ROOTS", json.dumps([str(source_root)]))

    hls_root = tmp_path / "hls"
    hls_root.mkdir(mode=0o700)
    hls_root.chmod(0o700)
    monkeypatch.setenv("OZMA_MEDIA_HLS_ROOT", str(hls_root))

    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision="source-r1",
        observed_at=now,
        reference="qualified-local-source",
        provider_item_id=provider_item_id,
        content_sha256=content_digest,
        destination_path_sha256=path_digest,
    )
    offer = DeliveryOffer(
        offer_id="compat-offer-reopen",
        work_id=catalog_item["media_identity"]["work_id"],
        edition_id=catalog_item["media_identity"]["edition_id"],
        rendition_id="source",
        provider="ozma-local",
        provider_item_id=provider_item_id,
        principal_scope=principal_scope,
        source_revision="source-r1",
        readiness=OfferReadiness.ready,
        observed_at=now,
        width=640,
        height=360,
        video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="compat-grant-reopen",
        offer_id=offer.offer_id,
        principal_scope=principal_scope,
        permissions=frozenset({"playback.read"}),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)

    class LocalAdapter:
        async def resolve_local_item_path(self, *, item_id, allowed_roots):
            return media_path

    adapter = LocalAdapter()
    presentation = MediaPresentationFormat(
        container="mov,mp4,m4a,3gp,3g2,mj2",
        duration_ms=10_000,
        video=VideoFormat(codec="h264", width=640, height=360, hdr=False),
        audio_tracks=[AudioFormat(
            codec="aac", stream_index=1, channels=2, language="English",
        )],
    )
    monkeypatch.setattr(routing.probe, "probe_local_file", lambda _path: presentation)
    monkeypatch.setattr(media_hls, "configured_hls_video_encoder", lambda: ("h264_nvenc", 0))
    packaged_sessions: list[str] = []

    def fake_package(_source, *, package_id, video_encoder, gpu_index, **_kwargs):
        assert video_encoder == "h264_nvenc"
        assert gpu_index == 0
        package_root = hls_root / package_id
        package_root.mkdir(mode=0o700)
        (package_root / "720p").mkdir(mode=0o700)
        (package_root / "master.m3u8").write_text("#EXTM3U\n720p/index.m3u8\n")
        (package_root / "720p" / "index.m3u8").write_text(
            "#EXTM3U\nsegment_00000.ts\n",
        )
        (package_root / "720p" / "segment_00000.ts").write_bytes(
            b"transcoded-segment",
        )
        for path in (
            package_root / "master.m3u8",
            package_root / "720p" / "index.m3u8",
            package_root / "720p" / "segment_00000.ts",
        ):
            path.chmod(0o600)
        packaged_sessions.append(package_id)
        return SimpleNamespace(
            total_bytes=100,
            audio_stream_index=1,
            audio_language="English",
            subtitle_stream_index=None,
            subtitle_language=None,
            subtitle_kind=None,
        )

    monkeypatch.setattr(media_hls, "package_hls_vod", fake_package)

    def make_client(runtime_object, index_object, sequence: int) -> TestClient:
        state = AppState()
        app = build_app(
            state,
            ScenarioManager(tmp_path / f"scenarios-{sequence}.json", state),
            streams=StreamManager(state, static_dir=tmp_path / f"streams-{sequence}"),
            auth_config=AuthConfig(enabled=True),
            user_manager=user_manager,
            jellyfin_compat_runtime=runtime_object,
        )
        app.state.media_catalog_runtime = (
            index_object, adapter, principal_scope, alice.id,
        )
        return TestClient(app)

    direct_profile = {
        "DirectPlayProfiles": [{
            "Type": "Video", "Container": "mp4",
            "VideoCodec": "h264", "AudioCodec": "aac",
        }],
    }
    hls_profile = {
        "DirectPlayProfiles": [{
            "Type": "Video", "Container": "mp4",
            "VideoCodec": "hevc", "AudioCodec": "aac",
        }],
        "TranscodingProfiles": [{
            "Type": "Video", "Protocol": "hls",
            "VideoCodec": "h264", "AudioCodec": "aac",
        }],
    }

    with make_client(runtime, index, 1) as client:
        login = client.post(
            "/Users/AuthenticateByName",
            json={"Username": "alice", "Pw": alice_password},
            headers={"X-Emby-Device-Id": "alice-device"},
        )
        assert login.status_code == 200
        alice_token = login.json()["AccessToken"]
        assert login.json()["User"]["Id"] == alice.id
        bob_login = client.post(
            "/Users/authenticatebyname",
            json={"Username": "bob", "Pw": bob_password},
            headers={"X-Emby-Device-Id": "bob-device"},
        )
        assert bob_login.status_code == 200
        bob_token = bob_login.json()["AccessToken"]
        assert bob_token != alice_token
        alice_headers = {"X-Emby-Token": alice_token}
        bob_headers = {"X-Emby-Token": bob_token}
        server_id = runtime.server_id

        direct_playback = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": alice.id, "DeviceProfile": direct_profile},
            headers=alice_headers,
        )
        assert direct_playback.status_code == 200
        direct_payload = direct_playback.json()
        assert len(direct_payload["MediaSources"]) == 1
        direct_session_id = direct_payload["PlaySessionId"]
        direct_source = direct_payload["MediaSources"][0]
        direct_url = urlsplit(direct_source["DirectStreamUrl"])
        direct_query = parse_qs(direct_url.query)
        direct_ticket = direct_query["api_key"][0]
        assert direct_query["PlaySessionId"] == [direct_session_id]
        assert _text_contains_secret(
            direct_source["DirectStreamUrl"], [alice_token],
        ) is False
        direct_range = client.get(
            direct_url.path + "?" + direct_url.query,
            headers={"Range": "bytes=10-19"},
        )
        assert direct_range.status_code == 206
        assert direct_range.content == b"0123456789"

        assert client.post(
            "/Sessions/Playing",
            json={
                "ItemId": media_id,
                "PlaySessionId": direct_session_id,
                "PositionTicks": 1_000_000,
                "IsPaused": False,
            },
            headers=alice_headers,
        ).status_code == 204
        assert client.post(
            "/Sessions/Playing/Progress",
            json={
                "ItemId": media_id,
                "PlaySessionId": direct_session_id,
                "PositionTicks": 2_000_000,
                "IsPaused": False,
            },
            headers=alice_headers,
        ).status_code == 204

        hls_playback = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": alice.id, "DeviceProfile": hls_profile},
            headers=alice_headers,
        )
        assert hls_playback.status_code == 200
        hls_payload = hls_playback.json()
        assert len(hls_payload["MediaSources"]) == 1
        hls_session_play_id = hls_payload["PlaySessionId"]
        hls_source = hls_payload["MediaSources"][0]
        hls_url = urlsplit(hls_source["StreamUrl"])
        hls_query = parse_qs(hls_url.query)
        hls_ticket = hls_query["api_key"][0]
        hls_master_path = hls_url.path
        hls_master_query = hls_url.query
        hls_session_id = hls_url.path.rsplit("/", 2)[1]
        assert runtime.hls_session_for_playback(hls_session_play_id) == hls_session_id
        assert client.post(
            "/Sessions/Playing",
            json={
                "ItemId": media_id,
                "PlaySessionId": hls_session_play_id,
                "PositionTicks": 500,
                "IsPaused": False,
            },
            headers=alice_headers,
        ).status_code == 204
        hls_master = client.get(hls_master_path + "?" + hls_master_query)
        assert hls_master.status_code == 200
        hls_variant_ref = next(
            line.strip() for line in hls_master.text.splitlines()
            if line.strip() and not line.startswith("#")
        )
        hls_variant_url = urlsplit(hls_variant_ref)
        hls_variant = client.get(hls_variant_url.path + "?" + hls_variant_url.query)
        assert hls_variant.status_code == 200
        hls_segment_ref = next(
            line.strip() for line in hls_variant.text.splitlines()
            if line.strip() and not line.startswith("#")
        )
        hls_segment_url = urlsplit(hls_segment_ref)
        hls_segment = client.get(hls_segment_url.path + "?" + hls_segment_url.query)
        assert hls_segment.status_code == 200
        assert hls_segment.content == b"transcoded-segment"

        with sqlite3.connect(database_path) as connection:
            token_hashes = {
                row[0] for row in connection.execute("SELECT token_hash FROM compat_tokens")
            }
            ticket_hashes = {
                row[0] for row in connection.execute(
                    "SELECT ticket_hash FROM compat_stream_tickets",
                )
            }
            hls_binding = connection.execute(
                "SELECT hls_session_id FROM compat_session_hls WHERE play_session_id=?",
                (hls_session_play_id,),
            ).fetchone()
        assert _token_hash(alice_token) in token_hashes
        assert _token_hash(direct_ticket) in ticket_hashes
        assert _token_hash(hls_ticket) in ticket_hashes
        assert hls_binding == (hls_session_id,)

        raw_secrets = [alice_token, bob_token, direct_ticket, hls_ticket]
        raw_users = (tmp_path / "users.json").read_text(encoding="utf-8")
        assert _text_contains_secret(raw_users, [alice_password, bob_password]) is False
        assert _sqlite_contains_secret(database_path, raw_secrets) is False
        assert _text_contains_secret(caplog.text, raw_secrets) is False

    # The original runtime and index instances are discarded; reopen the same
    # private SQLite paths with fresh instances and a fresh application.
    reopened_runtime = JellyfinCompatibilityRuntime(
        user_manager=user_manager,
        database_path=database_path,
        token_ttl_seconds=3600,
    )
    reopened_index = MediaIndex(index_path)
    assert (database_path.stat().st_mode & 0o777) == 0o600
    assert database_path.is_symlink() is False
    assert reopened_runtime.server_id == server_id
    assert reopened_runtime.authorize(alice_token).id == alice.id
    assert reopened_runtime.authorize(bob_token).id == bob.id

    with make_client(reopened_runtime, reopened_index, 2) as client:
        alice_headers = {"X-Emby-Token": alice_token}
        bob_headers = {"X-Emby-Token": bob_token}

        me = client.get("/Users/Me", headers=alice_headers)
        assert me.status_code == 200
        assert me.json()["Id"] == alice.id
        bob_me = client.get("/Users/Me", headers=bob_headers)
        assert bob_me.status_code == 200
        assert bob_me.json()["Id"] == bob.id

        direct_ticket_context = reopened_runtime.authorize_stream_ticket(
            direct_ticket, media_id,
        )
        assert direct_ticket_context is not None
        assert reopened_runtime.stream_ticket_is_active(
            direct_ticket_context, media_id,
        ) is True
        direct_session = reopened_runtime.playback_session(
            direct_session_id, alice.id, alice_token,
        )
        assert direct_session is not None
        assert direct_session["state"] == "playing"
        assert direct_session["position_ticks"] == 2_000_000
        sessions = client.get("/Sessions", headers=alice_headers)
        assert sessions.status_code == 200
        listed_sessions = {
            row["PlaySessionId"]: row for row in sessions.json()
        }
        assert direct_session_id in listed_sessions
        assert hls_session_play_id in listed_sessions
        assert listed_sessions[direct_session_id]["PlayState"]["PositionTicks"] == 2_000_000

        direct_resumed = client.get(
            direct_url.path + "?" + direct_url.query,
            headers={"Range": "bytes=20-29"},
        )
        assert direct_resumed.status_code == 206
        assert direct_resumed.content == b"0123456789"

        assert reopened_runtime.hls_session_for_playback(
            hls_session_play_id,
        ) == hls_session_id
        hls_binding_session = reopened_runtime.playback_session(
            hls_session_play_id, alice.id, alice_token,
        )
        assert hls_binding_session is not None
        assert hls_binding_session["state"] == "playing"
        hls_ticket_context = reopened_runtime.authorize_stream_ticket(
            hls_ticket, media_id,
        )
        assert hls_ticket_context is not None
        assert reopened_runtime.stream_ticket_is_active(
            hls_ticket_context, media_id,
        ) is True
        stored_hls = reopened_index.get_hls_session(hls_session_id, principal_scope)
        assert stored_hls is not None
        assert stored_hls.package_root == hls_root / hls_session_id

        master_after_reopen = client.get(hls_master_path + "?" + hls_master_query)
        assert master_after_reopen.status_code == 200
        variant_url_after_reopen = urlsplit(next(
            line.strip() for line in master_after_reopen.text.splitlines()
            if line.strip() and not line.startswith("#")
        ))
        variant_after_reopen = client.get(
            variant_url_after_reopen.path + "?" + variant_url_after_reopen.query,
        )
        assert variant_after_reopen.status_code == 200
        segment_url_after_reopen = urlsplit(next(
            line.strip() for line in variant_after_reopen.text.splitlines()
            if line.strip() and not line.startswith("#")
        ))
        segment_after_reopen = client.get(
            segment_url_after_reopen.path + "?" + segment_url_after_reopen.query,
        )
        assert segment_after_reopen.status_code == 200
        assert segment_after_reopen.content == b"transcoded-segment"

        # User isolation survives the reopen and applies to sessions, tickets,
        # and HLS bindings.
        assert reopened_runtime.playback_session(
            direct_session_id, bob.id, bob_token,
        ) is None
        assert reopened_runtime.playback_session(
            direct_session_id, alice.id, bob_token,
        ) is None
        with pytest.raises(ValueError):
            reopened_runtime.create_playback_session(
                alice_token, bob.id, media_id, offer.offer_id, grant.grant_id,
            )
        with pytest.raises(ValueError):
            reopened_runtime.issue_stream_ticket(
                alice_token, bob.id, media_id, offer.offer_id, grant.grant_id,
            )
        bob_sessions = client.get("/Sessions", headers=bob_headers)
        assert bob_sessions.status_code == 403
        assert _text_contains_secret(
            bob_sessions.text, [direct_session_id, hls_session_play_id],
        ) is False
        assert reopened_index.get_hls_session(hls_session_id, "viewer-other") is None
        bob_hls = client.get(hls_master_path, headers=bob_headers)
        assert bob_hls.status_code == 401

        # Missing on-disk package fails closed without disturbing unrelated
        # durable credentials/sessions; stopping clears the stale binding and
        # a fresh HLS preparation recovers using supported routes.
        package_root = stored_hls.package_root
        assert package_root.is_dir()
        shutil.rmtree(package_root)
        assert package_root.exists() is False
        missing_master = client.get(hls_master_path + "?" + hls_master_query)
        assert missing_master.status_code == 404
        direct_after_missing_package = client.get(
            direct_url.path + "?" + direct_url.query,
            headers={"Range": "bytes=0-9"},
        )
        assert direct_after_missing_package.status_code == 206
        assert direct_after_missing_package.content == b"0123456789"

        stopped = client.post(
            "/Sessions/Playing/Stopped",
            json={"ItemId": media_id, "PlaySessionId": hls_session_play_id},
            headers=alice_headers,
        )
        assert stopped.status_code == 204
        assert reopened_runtime.hls_session_for_playback(
            hls_session_play_id,
        ) is None
        assert reopened_index.get_hls_session(hls_session_id, principal_scope) is None

        fresh_playback = client.post(
            f"/Items/{media_id}/PlaybackInfo",
            json={"UserId": alice.id, "DeviceProfile": hls_profile},
            headers=alice_headers,
        )
        assert fresh_playback.status_code == 200
        fresh_payload = fresh_playback.json()
        assert len(fresh_payload["MediaSources"]) == 1
        fresh_session_play_id = fresh_payload["PlaySessionId"]
        fresh_url = urlsplit(fresh_payload["MediaSources"][0]["StreamUrl"])
        fresh_ticket = parse_qs(fresh_url.query)["api_key"][0]
        fresh_session_id = fresh_url.path.rsplit("/", 2)[1]
        assert fresh_session_id != hls_session_id
        assert reopened_runtime.hls_session_for_playback(
            fresh_session_play_id,
        ) == fresh_session_id
        fresh_master = client.get(fresh_url.path + "?" + fresh_url.query)
        assert fresh_master.status_code == 200
        assert client.post(
            "/Sessions/Playing/Stopped",
            json={"ItemId": media_id, "PlaySessionId": fresh_session_play_id},
            headers=alice_headers,
        ).status_code == 204

        final_secrets = [
            alice_token, bob_token, direct_ticket, hls_ticket, fresh_ticket,
        ]
        assert _sqlite_contains_secret(database_path, final_secrets) is False
        assert _text_contains_secret(caplog.text, final_secrets) is False


def test_compat_store_reopen_enforces_expiry_and_revocation(tmp_path, caplog):
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from users import UserManager

    caplog.set_level(logging.DEBUG, logger="ozma")
    user_manager = UserManager(tmp_path / "users.json")
    alice = user_manager.create_user("alice", "Alice", password="correct horse")
    bob = user_manager.create_user("bob", "Bob", password="battery staple")
    database_path = tmp_path / "private" / "compat.sqlite3"
    runtime = JellyfinCompatibilityRuntime(
        user_manager=user_manager,
        database_path=database_path,
        token_ttl_seconds=3600,
    )
    server_id = runtime.server_id

    # Revoking one stream ticket keeps the login token and its session intact.
    token_a, _ = runtime.authenticate("alice", "correct horse")
    assert token_a
    revoked_ticket = runtime.issue_stream_ticket(
        token_a, alice.id, "item-revoked-ticket", "offer", "grant",
    )
    session_a = runtime.create_playback_session(
        token_a, alice.id, "item-revoked-ticket", "offer", "grant",
    )
    hls_a = uuid.uuid4().hex
    runtime.bind_hls_session(session_a, hls_a)
    revoked_ticket_context = runtime.authorize_stream_ticket(
        revoked_ticket, "item-revoked-ticket",
    )
    assert revoked_ticket_context is not None
    assert runtime.revoke_stream_ticket(revoked_ticket) is True
    assert runtime.authorize_stream_ticket(
        revoked_ticket, "item-revoked-ticket",
    ) is None
    assert runtime.stream_ticket_is_active(
        revoked_ticket_context, "item-revoked-ticket",
    ) is False
    assert runtime.authorize(token_a).id == alice.id
    assert runtime.playback_session(
        session_a, alice.id, token_a,
    )["state"] == "created"
    assert runtime.hls_session_for_playback(session_a) == hls_a

    # Revoking a login token removes its tickets and stops its sessions.
    token_b, _ = runtime.authenticate("alice", "correct horse")
    assert token_b and token_b != token_a
    revoked_login_ticket = runtime.issue_stream_ticket(
        token_b, alice.id, "item-revoked-token", "offer", "grant",
    )
    session_b = runtime.create_playback_session(
        token_b, alice.id, "item-revoked-token", "offer", "grant",
    )
    hls_b = uuid.uuid4().hex
    runtime.bind_hls_session(session_b, hls_b)
    revoked_login_ticket_context = runtime.authorize_stream_ticket(
        revoked_login_ticket, "item-revoked-token",
    )
    assert revoked_login_ticket_context is not None
    assert runtime.revoke(token_b) is True
    assert runtime.authorize(token_b) is None
    assert runtime.authorize_stream_ticket(
        revoked_login_ticket, "item-revoked-token",
    ) is None
    assert runtime.stream_ticket_is_active(
        revoked_login_ticket_context, "item-revoked-token",
    ) is False
    assert runtime.playback_session(
        session_b, alice.id, token_b,
    )["state"] == "stopped"
    assert runtime.playback_session_is_active_for_ticket(
        session_b, "item-revoked-token", revoked_login_ticket_context,
    ) is False

    # Expiry is represented in the durable store: an expired login token with
    # its ticket, an expired ticket under a live login token, and an idle
    # playback session under another live token.
    token_c, _ = runtime.authenticate("alice", "correct horse")
    expired_ticket = runtime.issue_stream_ticket(
        token_c, alice.id, "item-expired", "offer", "grant",
    )
    session_c = runtime.create_playback_session(
        token_c, alice.id, "item-expired", "offer", "grant",
    )
    hls_c = uuid.uuid4().hex
    runtime.bind_hls_session(session_c, hls_c)
    expired_ticket_context = runtime.authorize_stream_ticket(
        expired_ticket, "item-expired",
    )
    assert expired_ticket_context is not None

    token_e, _ = runtime.authenticate("alice", "correct horse")
    ticket_only_expired = runtime.issue_stream_ticket(
        token_e, alice.id, "item-ticket-expired", "offer", "grant",
    )
    ticket_only_expired_context = runtime.authorize_stream_ticket(
        ticket_only_expired, "item-ticket-expired",
    )
    assert ticket_only_expired_context is not None

    token_d, _ = runtime.authenticate("alice", "correct horse")
    session_d = runtime.create_playback_session(
        token_d, alice.id, "item-idle", "offer", "grant",
    )

    now = int(time.time())
    with sqlite3.connect(database_path) as connection:
        connection.execute(
            "UPDATE compat_tokens SET expires_at=? WHERE token_hash=?",
            (now - 1, _token_hash(token_c)),
        )
        connection.execute(
            "UPDATE compat_stream_tickets SET expires_at=? WHERE ticket_hash=?",
            (now - 1, _token_hash(expired_ticket)),
        )
        connection.execute(
            "UPDATE compat_stream_tickets SET expires_at=? WHERE ticket_hash=?",
            (now - 1, _token_hash(ticket_only_expired)),
        )
        connection.execute(
            "UPDATE compat_sessions SET updated_at=? WHERE session_id=?",
            (now - runtime.SESSION_IDLE_TTL_SECONDS - 10, session_d),
        )

    del runtime
    reopened = JellyfinCompatibilityRuntime(
        user_manager=user_manager,
        database_path=database_path,
        token_ttl_seconds=3600,
    )
    assert reopened.server_id == server_id

    # Ticket revocation survives reopen without collaterally revoking login.
    assert reopened.authorize(token_a).id == alice.id
    assert reopened.authorize_stream_ticket(
        revoked_ticket, "item-revoked-ticket",
    ) is None
    assert reopened.stream_ticket_is_active(
        revoked_ticket_context, "item-revoked-ticket",
    ) is False
    assert reopened.playback_session(
        session_a, alice.id, token_a,
    )["state"] == "created"
    assert reopened.hls_session_for_playback(session_a) == hls_a
    assert reopened.hls_session_for_playback(session_b) == hls_b

    # Login revocation and its session stop remain durable.
    assert reopened.authorize(token_b) is None
    assert reopened.authorize_stream_ticket(
        revoked_login_ticket, "item-revoked-token",
    ) is None
    assert reopened.stream_ticket_is_active(
        revoked_login_ticket_context, "item-revoked-token",
    ) is False
    assert reopened.playback_session(
        session_b, alice.id, token_b,
    )["state"] == "stopped"
    assert reopened.playback_session_is_active_for_ticket(
        session_b, "item-revoked-token", revoked_login_ticket_context,
    ) is False

    # Expired tokens/tickets and idle sessions remain invalid after reopen.
    assert reopened.authorize(token_c) is None
    assert reopened.authorize_stream_ticket(expired_ticket, "item-expired") is None
    assert reopened.stream_ticket_is_active(
        expired_ticket_context, "item-expired",
    ) is False
    assert reopened.authorize(token_e).id == alice.id
    assert reopened.authorize_stream_ticket(
        ticket_only_expired, "item-ticket-expired",
    ) is None
    assert reopened.stream_ticket_is_active(
        ticket_only_expired_context, "item-ticket-expired",
    ) is False
    assert reopened.authorize(token_d).id == alice.id
    assert reopened.playback_session(session_d, alice.id, token_d) is None
    with sqlite3.connect(database_path) as connection:
        state_row = connection.execute(
            "SELECT state FROM compat_sessions WHERE session_id=?", (session_d,),
        ).fetchone()
    assert state_row == ("stopped",)

    # User isolation is enforced by token but not by accidentally sharing a
    # login or session identity.
    bob_token, bob_user = reopened.authenticate("bob", "battery staple")
    assert bob_user.id == bob.id
    assert bob_token != token_a
    assert reopened.playback_session(session_a, bob.id, bob_token) is None
    with pytest.raises(ValueError):
        reopened.create_playback_session(
            token_a, bob.id, "item-cross-user", "offer", "grant",
        )
    assert _text_contains_secret(caplog.text, [
        token_a, token_b, token_c, token_d, token_e, bob_token,
        revoked_ticket, revoked_login_ticket, expired_ticket,
        ticket_only_expired,
    ]) is False
