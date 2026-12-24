from __future__ import annotations

import asyncio
from dataclasses import replace
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import threading
import time
from types import SimpleNamespace

import httpx
import pytest

from controller import media_delivery, media_hls, media_hls_jobs
from controller.api import build_app
from controller.auth import AuthConfig, create_jwt
from controller.delivery_offers import (
    DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness,
)
from controller.media_hls_jobs import HlsJobFailure, HlsJobQueue, HlsQueueFull
from controller.media_index import MediaIndex, ProviderMediaItem
from controller.scenarios import ScenarioManager
from controller.state import AppState
from controller.transport import IdentityKeyPair


@pytest.fixture(scope="module")
def production_source(tmp_path_factory):
    ffmpeg = shutil.which("ffmpeg")
    if ffmpeg is None:
        pytest.skip("FFmpeg is required for the HLS preparation fixture.")
    root = tmp_path_factory.mktemp("hls-preparation-source")
    path = root / "Arrival.mp4"
    subprocess.run([
        ffmpeg, "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
        "-t", "3", "-map", "0:v:0", "-map", "1:a:0",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "28",
        "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k",
        "-movflags", "+faststart", "-y", str(path),
    ], check=True, timeout=60)
    return path


class _UnusedProviderAdapter:
    async def resolve_local_item_path(self, **_kwargs):
        raise AssertionError("Imported production fixture should resolve its adopted local path.")


def _clear_media_env(monkeypatch):
    for name in (
        "OZMA_MEDIA_INDEX_PATH", "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY",
        "OZMA_JELLYFIN_USER_ID", "OZMA_MEDIA_PRINCIPAL_SCOPE",
        "OZMA_MEDIA_PRINCIPAL_USER_ID", "OZMA_MEDIA_SOURCE_ROOTS",
        "OZMA_MEDIA_HLS_ROOT", "OZMA_MEDIA_HLS_VIDEO_ENCODER",
        "OZMA_MEDIA_HLS_GPU_INDEX",
    ):
        monkeypatch.delenv(name, raising=False)


def _production_fixture(tmp_path, source, monkeypatch):
    _clear_media_env(monkeypatch)
    media_root = tmp_path / "media"
    media_root.mkdir(mode=0o700)
    media_root.chmod(0o700)
    media_path = media_root / "Arrival.mp4"
    shutil.copyfile(source, media_path)
    media_path.chmod(0o600)
    content = media_path.read_bytes()
    content_hash = hashlib.sha256(content).hexdigest()
    path_hash = hashlib.sha256(str(media_path.resolve()).encode()).hexdigest()
    index_path = tmp_path / "index.sqlite"
    index = MediaIndex(index_path)
    index.sync("jellyfin", "viewer-a", [ProviderMediaItem(
        provider="jellyfin", provider_item_id="jf-1", principal_scope="viewer-a",
        title="Arrival", media_type="movie", source_revision="r1",
        provider_ids={"tmdb": "329865"}, raw_reference={
            "Id": "jf-1", "UserData": {"Played": False, "PlaybackPositionTicks": 42_000_000},
            "RunTimeTicks": 120_000_000,
        },
    )], cursor="c1", completed=True)
    imported_row = index.get_catalog_item("viewer-a", "jellyfin", "jf-1")
    index.record_migration_import(
        "33333333-3333-4333-8333-333333333333", "b" * 64,
        [{
            "provider_user_id": "11111111-1111-4111-8111-111111111111",
            "ozma_user_id": "22222222-2222-4222-8222-222222222222",
            "principal_scope": "viewer-a",
        }],
        [{
            "principal_scope": "viewer-a", "provider_item_id": "jf-1", "root_id": "movies",
            "relative_path": media_path.name, "size_bytes": len(content),
            "source_revision": "r1", "content_sha256": content_hash,
        }],
        [{key: imported_row[key] for key in (
            "principal_scope", "provider_item_id", "title", "media_type", "release_year",
            "provider_ids", "raw_reference", "source_revision", "observed_at",
        )}],
        [{"principal_scope": "viewer-a", "root_id": "movies", "local_root": str(media_root)}],
        [],
    )
    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="r1", observed_at=now,
        reference="jellyfin:jf-1:source-1", provider_item_id="jf-1",
        content_sha256=content_hash, destination_path_sha256=path_hash,
        video_codec="h264", width=640, height=360,
    )
    offer = DeliveryOffer(
        offer_id="offer:direct", work_id="movie:tmdb:329865", edition_id="edition:jf-1",
        rendition_id="h264-360p", provider="jellyfin", provider_item_id="jf-1",
        principal_scope="viewer-a", source_revision="r1", readiness=OfferReadiness.ready,
        observed_at=now, width=640, height=360, video_codec="h264",
        verified_readiness_evidence=evidence,
    )
    grant = OfferGrant(
        grant_id="grant:direct", offer_id=offer.offer_id, principal_scope="viewer-a",
        permissions=frozenset({"playback.read"}),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    hls_root = tmp_path / "hls"
    hls_root.mkdir(mode=0o700)
    hls_root.chmod(0o700)
    monkeypatch.setenv("OZMA_MEDIA_SOURCE_ROOTS", json.dumps([str(media_root)]))
    monkeypatch.setenv("OZMA_MEDIA_HLS_ROOT", str(hls_root))
    monkeypatch.setenv("OZMA_MEDIA_HLS_VIDEO_ENCODER", "libx264")
    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
    )
    app.state.media_catalog_runtime = (
        index, _UnusedProviderAdapter(), "viewer-a", "alice",
    )
    alice = create_jwt(keypair, ["read", "write"], subject="alice")
    bob = create_jwt(keypair, ["read", "write"], subject="bob")
    return SimpleNamespace(
        app=app, index=index, index_path=index_path, keypair=keypair,
        alice=alice, bob=bob, hls_root=hls_root, offer=offer, grant=grant,
        media_path=media_path, media_root=media_root,
    )


def _poll_status_sync(client, status_url, token, *, timeout=30):
    deadline = time.monotonic() + timeout
    statuses = []
    headers = {"Authorization": f"Bearer {token}"}
    while time.monotonic() < deadline:
        response = client.get(status_url, headers=headers)
        statuses.append(response.status_code)
        if response.status_code != 202:
            return response, statuses
        time.sleep(0.05)
    raise AssertionError("Timed out waiting for HLS preparation job.")


async def _poll_status_async(client, status_url, token, *, timeout=30):
    deadline = time.monotonic() + timeout
    statuses = []
    headers = {"Authorization": f"Bearer {token}"}
    while time.monotonic() < deadline:
        response = await client.get(status_url, headers=headers)
        statuses.append(response.status_code)
        if response.status_code != 202:
            return response, statuses
        await asyncio.sleep(0.05)
    raise AssertionError("Timed out waiting for HLS preparation job.")


def _async_client(app):
    return httpx.AsyncClient(
        transport=httpx.ASGITransport(app=app), base_url="http://testserver",
    )


def test_async_hls_opt_in_uses_real_production_fixture_and_preserves_sync_default(
    tmp_path, production_source, monkeypatch,
):
    fixture = _production_fixture(tmp_path, production_source, monkeypatch)
    headers = {"Authorization": f"Bearer {fixture.alice}"}
    async_headers = {**headers, "Prefer": "respond-async, handling=lenient"}
    offer_url = "/api/v1/media/offers/offer%3Adirect/hls"
    from fastapi.testclient import TestClient
    with TestClient(fixture.app) as client:
        sync_response = client.post(offer_url, headers=headers, json={})
        assert sync_response.status_code == 201, sync_response.text
        sync_payload = sync_response.json()
        assert sync_payload["session_id"] and len(sync_payload["session_id"]) == 32
        assert sync_payload["master_url"].startswith("/api/v1/media/hls/")
        assert client.delete(
            f"/api/v1/media/hls/{sync_payload['session_id']}", headers=headers,
        ).status_code == 204

        wait_pref = client.post(
            offer_url, headers={**headers, "Prefer": "wait=10"}, json={},
        )
        assert wait_pref.status_code == 201, wait_pref.text
        assert client.delete(
            f"/api/v1/media/hls/{wait_pref.json()['session_id']}", headers=headers,
        ).status_code == 204

        accepted = client.post(
            offer_url, headers=async_headers, json={"audio_stream_index": None},
        )
        assert accepted.status_code == 202, accepted.text
        accepted_payload = accepted.json()
        assert set(accepted_payload) == {"job_id", "status_url"}
        job_id = accepted_payload["job_id"]
        assert isinstance(job_id, str) and len(job_id) >= 16
        assert "offer" not in job_id and "direct" not in job_id
        status_url = accepted_payload["status_url"]
        assert status_url == f"/api/v1/media/hls-jobs/{job_id}"
        assert accepted.headers["location"] == status_url

        assert client.get(
            status_url, headers={"Authorization": f"Bearer {fixture.bob}"},
        ).status_code == 403
        assert client.get(status_url).status_code == 401

        ready, statuses = _poll_status_sync(client, status_url, fixture.alice)
        assert 202 in statuses or ready.status_code == 200
        assert ready.status_code == 200, ready.text
        ready_payload = ready.json()
        assert set(ready_payload) == set(sync_payload)
        assert ready_payload["session_id"] != sync_payload["session_id"]
        assert ready_payload["source_revision"] == "r1"
        assert ready_payload["audio_stream_index"] == 1
        assert ready_payload["variants"]
        master = client.get(ready_payload["master_url"], headers=headers)
        assert master.status_code == 200 and b"#EXTM3U" in master.content
        playlist = client.get(ready_payload["variants"][0]["playlist_url"], headers=headers)
        assert playlist.status_code == 200 and b"#EXTM3U" in playlist.content


def test_competing_async_submits_dedup_without_duplicate_packaging_or_request_retention(
    tmp_path, production_source, monkeypatch,
):
    fixture = _production_fixture(tmp_path, production_source, monkeypatch)
    calls = 0
    started = threading.Event()
    release = threading.Event()
    original = media_hls.package_hls_vod
    calls_lock = threading.Lock()

    def guarded_package(*args, **kwargs):
        nonlocal calls
        with calls_lock:
            calls += 1
        started.set()
        if not release.wait(timeout=15):
            raise RuntimeError("test did not release packaging")
        return original(*args, **kwargs)

    monkeypatch.setattr(media_hls, "package_hls_vod", guarded_package)
    offer_url = "/api/v1/media/offers/offer%3Adirect/hls"
    headers = {
        "Authorization": f"Bearer {fixture.alice}",
        "Prefer": "respond-async",
    }

    async def exercise():
        async with _async_client(fixture.app) as client:
            try:
                responses = await asyncio.gather(*(
                    client.post(
                        offer_url, headers=headers,
                        json={"audio_stream_index": None, "subtitle_stream_index": None},
                    ) for _ in range(5)
                ))
                assert all(response.status_code == 202 for response in responses)
                coordinates = {
                    (response.json()["job_id"], response.json()["status_url"])
                    for response in responses
                }
                assert len(coordinates) == 1
                job_id, status_url = next(iter(coordinates))
                assert status_url == f"/api/v1/media/hls-jobs/{job_id}"
                assert await asyncio.to_thread(started.wait, 10)
                assert calls == 1
                pending = await client.get(status_url, headers=headers)
                assert pending.status_code == 202
                assert pending.json()["job_id"] == job_id
                assert pending.json()["status"] in {"pending", "running"}

                job = fixture.app.state.media_hls_jobs._jobs[job_id]
                field_names = set(vars(job))
                assert "request" not in field_names
                assert not any(
                    type(value).__name__ in {"Request", "HTTPConnection", "WebSocket"}
                    for value in vars(job).values()
                )
                retained = repr(job) + repr(vars(job))
                assert fixture.alice not in retained
                assert "Authorization" not in retained and "Bearer" not in retained
                assert "media_hls_jobs" in media_hls_jobs.__name__

                release.set()
                ready, statuses = await _poll_status_async(
                    client, status_url, fixture.alice,
                )
                assert ready.status_code == 200, ready.text
                assert calls == 1
                assert ready.json()["session_id"]
                assert 202 in statuses
            finally:
                release.set()
                await fixture.app.state.media_hls_jobs.shutdown()

    asyncio.run(exercise())
    assert calls == 1


def test_async_hls_rechecks_revocation_and_cleans_reserved_session(
    tmp_path, production_source, monkeypatch,
):
    fixture = _production_fixture(tmp_path, production_source, monkeypatch)
    calls = 0
    started = threading.Event()
    release = threading.Event()
    original = media_hls.package_hls_vod

    def first_call_blocked(*args, **kwargs):
        nonlocal calls
        calls += 1
        if calls == 1:
            started.set()
            assert release.wait(timeout=15)
        return original(*args, **kwargs)

    monkeypatch.setattr(media_hls, "package_hls_vod", first_call_blocked)
    offer_url = "/api/v1/media/offers/offer%3Adirect/hls"
    headers = {
        "Authorization": f"Bearer {fixture.alice}",
        "Prefer": "respond-async",
    }

    async def exercise():
        async with _async_client(fixture.app) as client:
            try:
                accepted = await client.post(offer_url, headers=headers, json={})
                assert accepted.status_code == 202
                first_job = accepted.json()
                status_url = first_job["status_url"]
                assert await asyncio.to_thread(started.wait, 10)

                now = datetime.now(timezone.utc)
                assert fixture.index.revoke_offer_grant(
                    "viewer-a", fixture.grant.grant_id, at=now,
                )
                denied = await client.get(status_url, headers=headers)
                assert denied.status_code == 404
                assert "session_id" not in denied.json()

                release.set()
                job = fixture.app.state.media_hls_jobs._jobs[first_job["job_id"]]
                deadline = time.monotonic() + 15
                while job.state == "running" and time.monotonic() < deadline:
                    await asyncio.sleep(0.05)
                assert job.state == "failed"
                assert job.failure_status == 503
                assert fixture.index.cleanup_hls_sessions(at=now) == ()
                assert list(fixture.hls_root.iterdir()) == []
                assert (await client.get(status_url, headers=headers)).status_code == 404

                renewed = replace(fixture.grant, grant_id="grant:direct:renewed")
                fixture.index.put_offer_grant(renewed)
                second = await client.post(offer_url, headers=headers, json={})
                assert second.status_code == 202
                second_payload = second.json()
                assert second_payload["job_id"] != first_job["job_id"]
                ready, _statuses = await _poll_status_async(
                    client, second_payload["status_url"], fixture.alice,
                )
                assert ready.status_code == 200, ready.text
                assert ready.json()["session_id"]

                assert fixture.index.revoke_offer_grant(
                    "viewer-a", renewed.grant_id, at=datetime.now(timezone.utc),
                )
                revoked_ready = await client.get(
                    second_payload["status_url"], headers=headers,
                )
                assert revoked_ready.status_code == 404
                assert "session_id" not in revoked_ready.json()
            finally:
                release.set()
                await fixture.app.state.media_hls_jobs.shutdown()

    asyncio.run(exercise())


def test_async_hls_failure_is_sanitized_and_cleans_reservation(
    tmp_path, production_source, monkeypatch,
):
    fixture = _production_fixture(tmp_path, production_source, monkeypatch)

    def fail_package(*_args, **_kwargs):
        raise RuntimeError("secret provider token /private/source/path")

    monkeypatch.setattr(media_hls, "package_hls_vod", fail_package)
    headers = {
        "Authorization": f"Bearer {fixture.alice}",
        "Prefer": "respond-async",
    }
    from fastapi.testclient import TestClient
    with TestClient(fixture.app) as client:
        accepted = client.post(
            "/api/v1/media/offers/offer%3Adirect/hls", headers=headers, json={},
        )
        assert accepted.status_code == 202
        job_id = accepted.json()["job_id"]
        failed, _statuses = _poll_status_sync(
            client, accepted.json()["status_url"], fixture.alice,
        )
        assert failed.status_code == 503
        assert failed.json() == {
            "job_id": job_id, "status": "failed",
            "detail": "HLS package could not be safely prepared",
        }
        assert "secret" not in failed.text and "/private" not in failed.text
        job = fixture.app.state.media_hls_jobs._jobs[job_id]
        assert job.failure_status == 503
        assert job.failure_detail == "HLS package could not be safely prepared"
        assert fixture.index.cleanup_hls_sessions(at=datetime.now(timezone.utc)) == ()
        assert list(fixture.hls_root.iterdir()) == []

        retry = client.post(
            "/api/v1/media/offers/offer%3Adirect/hls", headers=headers, json={},
        )
        assert retry.status_code == 202
        assert retry.json()["job_id"] != job_id


def test_async_hls_job_restart_fails_closed_and_cleans_orphan(
    tmp_path, production_source, monkeypatch,
):
    fixture = _production_fixture(tmp_path, production_source, monkeypatch)
    started = threading.Event()
    release = threading.Event()
    original = media_hls.package_hls_vod

    def blocked_first_package(*args, **kwargs):
        started.set()
        assert release.wait(timeout=15)
        return original(*args, **kwargs)

    removed_existing = threading.Event()
    original_remove = media_hls.remove_hls_package

    def observe_remove(root, package_root):
        candidate = Path(package_root)
        existed = candidate.exists() or (Path(root) / f".building-{candidate.name}").exists()
        result = original_remove(root, package_root)
        if existed:
            removed_existing.set()
        return result

    monkeypatch.setattr(media_hls, "package_hls_vod", blocked_first_package)
    monkeypatch.setattr(media_hls, "remove_hls_package", observe_remove)
    offer_url = "/api/v1/media/offers/offer%3Adirect/hls"
    headers = {
        "Authorization": f"Bearer {fixture.alice}",
        "Prefer": "respond-async",
    }
    from fastapi.testclient import TestClient
    with TestClient(fixture.app) as client:
        accepted = client.post(offer_url, headers=headers, json={})
        assert accepted.status_code == 202
        job_id = accepted.json()["job_id"]
        status_url = accepted.json()["status_url"]
        assert started.wait(timeout=10)
        pending = client.get(status_url, headers=headers)
        assert pending.status_code == 202
        # Unblock the encoder thread only after shutdown has cancelled the
        # worker; it must still clean up the package it produces.
        timer = threading.Timer(0.3, release.set)
        timer.start()
    timer.join(timeout=5)
    assert removed_existing.wait(timeout=15)
    # The cancelled worker removes any package the already-running thread
    # produced before finishing.
    assert list(fixture.hls_root.iterdir()) == []
    restarted_index = MediaIndex(fixture.index_path)
    assert restarted_index.cleanup_hls_sessions(at=datetime.now(timezone.utc)) == ()

    restarted_state = AppState()
    restarted_app = build_app(
        restarted_state, ScenarioManager(tmp_path / "scenarios-restarted.json", restarted_state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=fixture.keypair,
    )
    restarted_app.state.media_catalog_runtime = (
        restarted_index, _UnusedProviderAdapter(), "viewer-a", "alice",
    )
    with TestClient(restarted_app) as client:
        old_job = client.get(status_url, headers=headers)
        assert old_job.status_code == 404
        assert job_id not in restarted_app.state.media_hls_jobs._jobs


def test_async_post_after_delete_starts_new_job_and_session(
    tmp_path, production_source, monkeypatch,
):
    fixture = _production_fixture(tmp_path, production_source, monkeypatch)
    headers = {
        "Authorization": f"Bearer {fixture.alice}",
        "Prefer": "respond-async",
    }
    offer_url = "/api/v1/media/offers/offer%3Adirect/hls"
    body = {"audio_stream_index": 1}
    from fastapi.testclient import TestClient
    with TestClient(fixture.app) as client:
        first = client.post(offer_url, headers=headers, json=body)
        assert first.status_code == 202, first.text
        first_job = first.json()
        first_ready, _ = _poll_status_sync(
            client, first_job["status_url"], fixture.alice,
        )
        assert first_ready.status_code == 200, first_ready.text
        first_session = first_ready.json()["session_id"]
        assert client.delete(
            f"/api/v1/media/hls/{first_session}",
            headers={"Authorization": f"Bearer {fixture.alice}"},
        ).status_code == 204

        repeat = client.post(offer_url, headers=headers, json=body)
        assert repeat.status_code == 202, repeat.text
        repeat_job = repeat.json()
        assert repeat_job["job_id"] != first_job["job_id"]
        repeat_ready, statuses = _poll_status_sync(
            client, repeat_job["status_url"], fixture.alice,
        )
        assert repeat_ready.status_code == 200, repeat_ready.text
        assert 202 in statuses
        second_session = repeat_ready.json()["session_id"]
        assert second_session != first_session
        master = client.get(
            repeat_ready.json()["master_url"],
            headers={"Authorization": f"Bearer {fixture.alice}"},
        )
        assert master.status_code == 200 and b"#EXTM3U" in master.content


def test_cancellation_during_threaded_source_open_closes_descriptor(
    tmp_path, production_source, monkeypatch,
):
    fixture = _production_fixture(tmp_path, production_source, monkeypatch)
    opened = threading.Event()
    release = threading.Event()
    holder = {}
    original_open = media_delivery.open_verified_media_file

    def blocked_open(path, **kwargs):
        result = original_open(path, **kwargs)
        holder["fd"] = result[0]
        opened.set()
        assert release.wait(timeout=15)
        return result

    monkeypatch.setattr(media_delivery, "open_verified_media_file", blocked_open)
    headers = {
        "Authorization": f"Bearer {fixture.alice}",
        "Prefer": "respond-async",
    }
    offer_url = "/api/v1/media/offers/offer%3Adirect/hls"
    from fastapi.testclient import TestClient
    with TestClient(fixture.app) as client:
        try:
            accepted = client.post(offer_url, headers=headers, json={})
            assert accepted.status_code == 202, accepted.text
            payload = accepted.json()
            assert opened.wait(timeout=10)
            job = fixture.app.state.media_hls_jobs._jobs[payload["job_id"]]
            job.expires_at = time.monotonic() - 1
            expired = client.get(payload["status_url"], headers=headers)
            assert expired.status_code == 404
            fd = holder["fd"]
            os.fstat(fd)
            release.set()
            deadline = time.monotonic() + 10
            while True:
                try:
                    os.fstat(fd)
                except OSError:
                    break
                assert time.monotonic() < deadline
                time.sleep(0.01)
            assert fixture.index.cleanup_hls_sessions(
                at=datetime.now(timezone.utc),
            ) == ()
            assert list(fixture.hls_root.iterdir()) == []
        finally:
            release.set()


@pytest.mark.parametrize("cancel_via", ["ttl", "worker_cancel"])
def test_cancelled_encoder_respects_bound_and_does_not_leak_packages(
    tmp_path, production_source, monkeypatch, cancel_via,
):
    fixture = _production_fixture(tmp_path, production_source, monkeypatch)
    assert fixture.app.state.media_hls_jobs.max_parallelism == 1
    lock = threading.Lock()
    active = 0
    peak = 0
    calls = 0
    first_started = threading.Event()
    second_started = threading.Event()
    release_first = threading.Event()
    release_second = threading.Event()
    original = media_hls.package_hls_vod

    def guarded_package(*args, **kwargs):
        nonlocal active, peak, calls
        with lock:
            calls += 1
            call_number = calls
            active += 1
            peak = max(peak, active)
        try:
            if call_number == 1:
                first_started.set()
                assert release_first.wait(timeout=15)
            elif call_number == 2:
                second_started.set()
                assert release_second.wait(timeout=15)
            return original(*args, **kwargs)
        finally:
            with lock:
                active -= 1

    monkeypatch.setattr(media_hls, "package_hls_vod", guarded_package)
    headers = {
        "Authorization": f"Bearer {fixture.alice}",
        "Prefer": "respond-async",
    }
    offer_url = "/api/v1/media/offers/offer%3Adirect/hls"

    async def exercise():
        async with _async_client(fixture.app) as client:
            try:
                first = await client.post(offer_url, headers=headers, json={})
                assert first.status_code == 202, first.text
                first_payload = first.json()
                assert await asyncio.to_thread(first_started.wait, 10)
                first_job = fixture.app.state.media_hls_jobs._jobs[
                    first_payload["job_id"]
                ]
                if cancel_via == "ttl":
                    first_job.expires_at = time.monotonic() - 1
                    expired = await client.get(
                        first_payload["status_url"], headers=headers,
                    )
                    assert expired.status_code == 404
                else:
                    workers = list(fixture.app.state.media_hls_jobs._workers)
                    assert len(workers) == 1
                    workers[0].cancel()
                    deadline = time.monotonic() + 5
                    while first_job.state == "running":
                        assert time.monotonic() < deadline
                        await asyncio.sleep(0.01)
                    assert first_job.state == "failed"

                second = await client.post(
                    offer_url, headers=headers, json={"audio_stream_index": 1},
                )
                assert second.status_code == 202, second.text
                second_payload = second.json()
                await asyncio.sleep(0.25)
                assert not second_started.is_set()
                assert active == 1 and peak == 1

                release_first.set()
                assert await asyncio.to_thread(second_started.wait, 10)
                assert peak == 1
                release_second.set()
                ready, _ = await _poll_status_async(
                    client, second_payload["status_url"], fixture.alice,
                )
                assert ready.status_code == 200, ready.text
                second_session = ready.json()["session_id"]
                assert {
                    path.name for path in fixture.hls_root.iterdir()
                } == {second_session}
                assert fixture.index.cleanup_hls_sessions(
                    at=datetime.now(timezone.utc),
                ) == ()
            finally:
                release_first.set()
                release_second.set()
                await fixture.app.state.media_hls_jobs.shutdown()

    asyncio.run(exercise())


def test_bounded_queue_parallelism_ttl_failure_retry_and_shutdown():
    now = [100.0]

    async def scenario():
        def make_offer(offer_id="offer:bounded", revision="r1"):
            observed_at = datetime.now(timezone.utc)
            return DeliveryOffer(
                offer_id=offer_id, work_id="movie:tmdb:1", edition_id="edition:1",
                rendition_id="h264-360p", provider="jellyfin", provider_item_id=offer_id,
                principal_scope="viewer-a", source_revision=revision,
                readiness=OfferReadiness.ready, observed_at=observed_at,
                width=640, height=360, video_codec="h264",
                verified_readiness_evidence=OfferEvidence(
                    kind=OfferEvidenceKind.destination_readback,
                    source_revision=revision, observed_at=observed_at,
                    reference="readback:1", provider_item_id=offer_id,
                    content_sha256="a" * 64, destination_path_sha256="b" * 64,
                ),
            )

        release = asyncio.Event()
        active = 0
        peak = 0
        handled = []

        async def blocking_handler(job):
            nonlocal active, peak
            active += 1
            peak = max(peak, active)
            handled.append(job.offer_id)
            try:
                await release.wait()
                return {"session_id": "s" * 32, "offer": job.offer_id}
            finally:
                active -= 1

        queue = HlsJobQueue(
            blocking_handler, max_parallelism=2, max_pending=3, max_jobs=4,
            ttl_seconds=10, clock=lambda: now[0],
        )
        common = {
            "principal_scope": "viewer-a", "principal_user_id": "alice",
            "grant_id": "grant:1", "audio_stream_index": None,
            "subtitle_stream_index": None, "source_roots": (Path("/srv/media"),),
            "hls_root": Path("/srv/hls"), "video_encoder": "libx264", "gpu_index": None,
            "runtime_index_id": 11, "runtime_adapter_id": 22,
        }
        first = await queue.submit(offer=make_offer(), **common)
        second = await queue.submit(offer=make_offer(), **common)
        assert second.job_id == first.job_id
        third = await queue.submit(
            offer=make_offer(revision="r2"), **common,
        )
        fourth = await queue.submit(
            offer=make_offer(revision="r3"), **common,
        )
        with pytest.raises(HlsQueueFull) as full:
            await queue.submit(offer=make_offer(revision="r4"), **common)
        assert full.value.status_code == 429
        # A duplicate of an existing live job is still returned when full.
        duplicate = await queue.submit(offer=make_offer(revision="r2"), **common)
        assert duplicate.job_id == third.job_id
        for _ in range(5):
            await asyncio.sleep(0)
        assert active == 2 and peak == 2
        assert set(handled) <= {"offer:bounded"}
        assert queue.get(
            first.job_id, principal_scope="viewer-a", principal_user_id="alice",
        ).state == "running"
        assert queue.get(
            first.job_id, principal_scope="viewer-a", principal_user_id="bob",
        ) is None

        release.set()
        deadline = time.monotonic() + 5
        while any(job.state != "ready" for job in queue._jobs.values()):
            assert time.monotonic() < deadline
            await asyncio.sleep(0.01)
        assert peak == 2
        assert len([job for job in queue._jobs.values() if job.state == "ready"]) == 3
        assert queue._dedup[first.dedup_key] == first.job_id
        assert third.job_id != first.job_id and fourth.job_id not in {
            first.job_id, third.job_id,
        }

        now[0] += 11
        assert queue.get(
            first.job_id, principal_scope="viewer-a", principal_user_id="alice",
        ) is None
        assert queue._jobs == {} and queue._dedup == {}
        await queue.shutdown()

        attempts = 0

        async def failing_once(job):
            nonlocal attempts
            attempts += 1
            if attempts == 1:
                raise HlsJobFailure(422, "Selected audio track is unavailable")
            return {"session_id": "x" * 32}

        retry_queue = HlsJobQueue(failing_once, clock=lambda: now[0], ttl_seconds=10)
        failed = await retry_queue.submit(offer=make_offer(), **common)
        deadline = time.monotonic() + 5
        while failed.state != "failed":
            assert time.monotonic() < deadline
            await asyncio.sleep(0.01)
        assert failed.failure_status == 422
        assert failed.failure_detail == "Selected audio track is unavailable"
        retried = await retry_queue.submit(offer=make_offer(), **common)
        assert retried.job_id != failed.job_id
        deadline = time.monotonic() + 5
        while retried.state != "ready":
            assert time.monotonic() < deadline
            await asyncio.sleep(0.01)
        await retry_queue.shutdown()
        assert retry_queue._jobs == {} and retry_queue._dedup == {}
        with pytest.raises(HlsJobFailure) as stopped:
            await retry_queue.submit(offer=make_offer(), **common)
        assert stopped.value.status_code == 503

    asyncio.run(scenario())
