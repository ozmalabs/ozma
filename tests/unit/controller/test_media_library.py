from __future__ import annotations

import json
from datetime import datetime, timedelta, timezone
import hashlib
import shutil
import subprocess
from urllib.parse import quote

import pytest
from fastapi.testclient import TestClient

from controller.api import build_app
from controller.auth import AuthConfig, create_jwt
from controller.media_index import MediaIndex
from controller.media_library import register_local_library, resolve_registered_local_path
from controller.scenarios import ScenarioManager
from controller.state import AppState
from controller.transport import IdentityKeyPair

def test_local_probe_rejects_malformed_ffprobe_shapes(monkeypatch, tmp_path):
    from controller import media_library

    monkeypatch.setattr(media_library.shutil, "which", lambda _name: "/usr/bin/ffprobe")
    valid = {"streams": [{
        "codec_type": "video", "index": 0, "codec_name": "H264", "width": 1920, "height": 1080,
    }, {"codec_type": "audio", "codec_name": "aac", "index": 1}]}

    def run_with(payload):
        monkeypatch.setattr(media_library.subprocess, "run", lambda *_args, **_kwargs: subprocess.CompletedProcess(
            ["ffprobe"], 0, stdout=json.dumps(payload), stderr="",
        ))

    run_with(valid)
    assert media_library._probe(tmp_path / "valid.mkv") == (1920, 1080, "h264", ("1",), ())
    for payload in (
        [],
        {"streams": [None]},
        {"streams": [{"codec_type": "video", "index": 0, "width": True, "height": 1080, "codec_name": "h264"}]},
        {"streams": [
            {"codec_type": "video", "index": 0, "width": 1920, "height": 1080, "codec_name": "h264"},
            {"codec_type": "audio", "codec_name": "aac", "index": True},
        ]},
        {"streams": [
            {"codec_type": "video", "index": 0, "width": 1920, "height": 1080, "codec_name": "h264"},
            {"codec_type": "subtitle", "codec_name": "srt", "index": -1},
        ]},
        {"streams": [
            {"codec_type": "video", "index": 0, "width": 1920, "height": 1080, "codec_name": "h264"},
            {"codec_type": "audio", "codec_name": "aac", "index": 0},
        ]},
        {"streams": [
            {"codec_type": "video", "index": 0, "width": 1920, "height": 1080, "codec_name": "h264"},
            {"codec_type": "audio", "codec_name": "aac"},
        ]},
    ):
        run_with(payload)
        with pytest.raises(ValueError, match="ffprobe|dimensions|stream metadata"):
            media_library._probe(tmp_path / "malformed.mkv")



def test_local_scan_rolls_back_catalog_and_offers_as_one_publication(tmp_path, monkeypatch):
    ffmpeg = shutil.which("ffmpeg")
    if ffmpeg is None or shutil.which("ffprobe") is None:
        pytest.skip("FFmpeg and ffprobe are required for local library qualification")
    root = tmp_path / "library"
    root.mkdir()

    def make_video(path):
        subprocess.run([
            ffmpeg, "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            "testsrc2=size=32x18:rate=2:duration=1", "-c:v", "libx264", "-preset",
            "ultrafast", "-pix_fmt", "yuv420p", "-y", str(path),
        ], check=True, timeout=30)

    first = root / "First.mp4"
    second = root / "Second.mp4"
    make_video(first)
    index = MediaIndex(tmp_path / "media.sqlite")
    scope = "household/alice"
    register_local_library(index, scope, roots=(root,))
    first_id = hashlib.sha256(f"0\0{first.name}".encode()).hexdigest()
    first_before = index.get_catalog_item(scope, "ozma-local", first_id)
    first_offer_before = index.authorize_delivery_offer(scope, f"ozma-local:{first_id}")
    assert first_before is not None and first_offer_before is not None

    make_video(second)
    publish_one = index._publish_verified_offer_in_transaction
    calls = 0

    def fail_after_first_offer(db, offer, evidence, grant, now):
        nonlocal calls
        calls += 1
        published = publish_one(db, offer, evidence, grant, now)
        if calls == 2:
            raise RuntimeError("injected second-offer publication failure")
        return published

    monkeypatch.setattr(index, "_publish_verified_offer_in_transaction", fail_after_first_offer)
    with pytest.raises(RuntimeError, match="injected second-offer"):
        register_local_library(index, scope, roots=(root,))

    second_id = hashlib.sha256(f"0\0{second.name}".encode()).hexdigest()
    assert calls == 2
    assert index.get_catalog_item(scope, "ozma-local", first_id) == first_before
    assert index.get_catalog_item(scope, "ozma-local", second_id) is None
    assert index.authorize_delivery_offer(scope, f"ozma-local:{first_id}") == first_offer_before
    assert index.authorize_delivery_offer(scope, f"ozma-local:{second_id}") is None


def test_local_library_registration_and_provider_free_range_delivery(tmp_path, monkeypatch):
    ffmpeg = shutil.which("ffmpeg")
    if ffmpeg is None or shutil.which("ffprobe") is None:
        pytest.skip("FFmpeg and ffprobe are required for local library qualification")
    root = tmp_path / "library"
    root.mkdir()
    media = root / "Example Movie.mp4"
    subtitle_file = tmp_path / "captions.srt"
    subtitle_file.write_text(
        "1\n00:00:00,500 --> 00:00:01,800\nNATIVE HLS CAPTION\n", encoding="utf-8",
    )
    subprocess.run([
        ffmpeg, "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
        "testsrc2=size=320x180:rate=12", "-f", "lavfi", "-i",
        "sine=frequency=440:sample_rate=48000", "-i", str(subtitle_file),
        "-t", "2", "-map", "0:v:0", "-map", "1:a:0", "-map", "2:s:0",
        "-vf", "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv",
        "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac",
        "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709",
        "-color_range", "tv", "-c:s", "mov_text", "-metadata:s:s:0", "language=eng",
        "-y", str(media),
    ], check=True, timeout=30)
    expected_bytes = media.read_bytes()
    index = MediaIndex(tmp_path / "media.sqlite")
    scan_time = datetime.now(timezone.utc) - timedelta(minutes=10)
    result = register_local_library(index, "household/alice", roots=(root,), at=scan_time)
    assert result == {"scanned": 1, "offers_published": 1}
    item_id = index.search_page("household/alice", "Example Movie", limit=10).items[0]["provider_item_id"]
    item = index.get_catalog_item("household/alice", "ozma-local", item_id)
    assert item["raw_reference"] == {"root_index": 0, "relative_path": media.name}
    assert item["media_identity"]["work_id"] == f"asset:ozma-local:{item_id}"
    offer_id = f"ozma-local:{item_id}"
    offer, grant = index.authorize_delivery_offer("household/alice", offer_id)
    assert offer.provider == "ozma-local"
    assert offer.work_id == item["media_identity"]["work_id"]
    assert grant.allows_playback(offer, "household/alice", offer.observed_at)
    assert resolve_registered_local_path(index, "household/alice", item_id, (root,)) == media

    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(tmp_path / "media.sqlite"))
    monkeypatch.setenv("OZMA_MEDIA_PRINCIPAL_SCOPE", "household/alice")
    monkeypatch.setenv("OZMA_MEDIA_PRINCIPAL_USER_ID", "alice")
    monkeypatch.setenv("OZMA_MEDIA_SOURCE_ROOTS", json.dumps([str(root)]))
    for name in ("OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY", "OZMA_JELLYFIN_USER_ID"):
        monkeypatch.delenv(name, raising=False)
    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
    )
    alice = create_jwt(keypair, ["read", "write"], subject="alice")
    bob = create_jwt(keypair, ["read"], subject="bob")
    url = f"/api/v1/media/offers/{quote(offer_id, safe='')}/content"
    with TestClient(app) as client:
        ticket = client.post(
            f"/api/v1/media/offers/{offer_id}/content-ticket",
            headers={"Authorization": f"Bearer {alice}"},
        )
        assert ticket.status_code == 200
        assert ticket.json()["content_url"] == url
        head = client.head(url)
        assert head.status_code == 200
        assert head.content == b""
        assert int(head.headers["Content-Length"]) == len(expected_bytes)
        assert app.state.media_catalog_runtime[1] is None
        catalog = client.get(
            "/api/v1/media/catalog/search?q=Example%20Movie",
            headers={"Authorization": f"Bearer {alice}"},
        )
        assert catalog.status_code == 200
        assert catalog.json()["items"][0]["media_identity"]["work_id"] == offer.work_id
        selected = client.get(
            f"/api/v1/media/offers/select?work_id={offer.work_id}&edition_id={offer.edition_id}",
            headers={"Authorization": f"Bearer {alice}"},
        )
        assert selected.status_code == 200, selected.text
        assert client.get(url, headers={"Authorization": f"Bearer {bob}"}).status_code == 403
        tracks = client.get(
            f"/api/v1/media/offers/{offer_id}/tracks",
            headers={"Authorization": f"Bearer {alice}"},
        )
        assert tracks.status_code == 200
        assert tracks.json()["video_codec"] == "h264"
        assert len(tracks.json()["subtitle_tracks"]) == 1
        subtitle_index = tracks.json()["subtitle_tracks"][0]["stream_index"]
        hls_root = tmp_path / "hls"
        hls_root.mkdir(mode=0o700)
        hls_root.chmod(0o700)
        monkeypatch.setenv("OZMA_MEDIA_HLS_ROOT", str(hls_root))
        monkeypatch.setenv("OZMA_MEDIA_HLS_VIDEO_ENCODER", "libx264")
        hls = client.post(
            f"/api/v1/media/offers/{offer_id}/hls",
            headers={"Authorization": f"Bearer {alice}"},
            json={
                "audio_stream_index": tracks.json()["audio_tracks"][0]["stream_index"],
                "subtitle_stream_index": subtitle_index,
            },
        )
        assert hls.status_code == 201, hls.text
        assert hls.json()["subtitle_stream_index"] == subtitle_index
        assert hls.json()["subtitle_language"] == "eng"
        master = client.get(
            hls.json()["master_url"], headers={"Authorization": f"Bearer {alice}"},
        )
        assert master.status_code == 200
        playlist_url = hls.json()["variants"][0]["playlist_url"]
        playlist = client.get(playlist_url, headers={"Authorization": f"Bearer {alice}"})
        assert playlist.status_code == 200
        segment_path = next(line for line in playlist.text.splitlines() if line.endswith(".ts"))
        segment = client.get(
            playlist_url.rsplit("/", 1)[0] + "/" + segment_path,
            headers={"Authorization": f"Bearer {alice}"},
        )
        assert segment.status_code == 200
        assert segment.content.startswith(b"\x47")
        baseline_hls = client.post(
            f"/api/v1/media/offers/{offer_id}/hls",
            headers={"Authorization": f"Bearer {alice}"},
            json={"audio_stream_index": tracks.json()["audio_tracks"][0]["stream_index"]},
        )
        assert baseline_hls.status_code == 201, baseline_hls.text

        def decoded_caption_region(session: dict) -> tuple[int, int, bytes]:
            variant = session["variants"][0]
            playlist_path = hls_root / session["session_id"] / variant["name"] / "index.m3u8"
            probe = subprocess.run([
                shutil.which("ffprobe"), "-v", "error", "-select_streams", "v:0",
                "-show_entries", "stream=width,height", "-of", "json", str(playlist_path),
            ], check=True, capture_output=True, text=True, timeout=20)
            stream = json.loads(probe.stdout)["streams"][0]
            width, height = int(stream["width"]), int(stream["height"])
            decoded = subprocess.run([
                shutil.which("ffmpeg"), "-hide_banner", "-loglevel", "error", "-i",
                str(playlist_path), "-ss", "1.0", "-frames:v", "1", "-f", "rawvideo",
                "-pix_fmt", "gray", "pipe:1",
            ], check=True, capture_output=True, timeout=30).stdout
            assert len(decoded) == width * height
            return width, height, decoded[(height * 5 // 6) * width:]

        selected_width, selected_height, selected_caption = decoded_caption_region(hls.json())
        baseline_width, baseline_height, baseline_caption = decoded_caption_region(baseline_hls.json())
        assert (selected_width, selected_height) == (baseline_width, baseline_height)
        assert len(selected_caption) == len(baseline_caption)
        caption_pixels = sum(
            abs(left - right) > 10 for left, right in zip(selected_caption, baseline_caption)
        )
        assert caption_pixels >= 500

        for session in (hls.json(), baseline_hls.json()):
            closed = client.delete(
                f"/api/v1/media/hls/{session['session_id']}",
                headers={"Authorization": f"Bearer {alice}"},
            )
            assert closed.status_code == 204
        monkeypatch.delenv("OZMA_MEDIA_HLS_VIDEO_ENCODER", raising=False)
        monkeypatch.delenv("OZMA_MEDIA_HLS_GPU_INDEX", raising=False)
        from controller import media_hls

        def fail_nvenc_initialization(*_args, **_kwargs):
            raise media_hls.HlsPackagingError(
                "NVIDIA HLS encoding could not initialize; GPU memory or driver resources may be unavailable.",
                code="NVENC_UNAVAILABLE",
            )

        monkeypatch.setattr(media_hls, "_run_bounded", fail_nvenc_initialization)
        unavailable = client.post(
            f"/api/v1/media/offers/{offer_id}/hls",
            headers={"Authorization": f"Bearer {alice}"},
            json={"audio_stream_index": tracks.json()["audio_tracks"][0]["stream_index"]},
        )
        assert unavailable.status_code == 503
        assert "GPU 0" in unavailable.json()["detail"]
        assert "memory or driver resources may be unavailable" in unavailable.json()["detail"]
        assert not list(hls_root.iterdir())

        ranged = client.get(
            url, headers={"Authorization": f"Bearer {alice}", "Range": "bytes=0-15"},
        )
        assert ranged.status_code == 206
        assert ranged.content == expected_bytes[:16]
        assert ranged.headers["Content-Range"] == f"bytes 0-15/{len(expected_bytes)}"
        outside = client.get(
            url, headers={"Authorization": f"Bearer {alice}"},
        )
        assert outside.status_code == 200
        assert outside.content == expected_bytes

        from controller.routing.probe import probe_local_file as probe_source

        def revoke_after_probe(path):
            presentation = probe_source(path)
            assert index.revoke_offer_grant("household/alice", grant.grant_id)
            return presentation

        monkeypatch.setattr(
            "controller.routing.probe.probe_local_file", revoke_after_probe,
        )
        tracks_after_revocation = client.get(
            f"/api/v1/media/offers/{offer_id}/tracks",
            headers={"Authorization": f"Bearer {alice}"},
        )
        assert tracks_after_revocation.status_code == 404

    # Re-registration observes a changed revision and withdraws authorization
    # for the previous bytes before publishing a replacement grant.
    with media.open("ab") as output:
        output.write(b"revision-change")
    register_local_library(index, "household/alice", roots=(root,))
    assert index.authorize_delivery_offer("household/alice", offer_id) is not None
    assert not index.offer_grant_is_active(
        "household/alice", offer_id, grant.grant_id, expected_offer=offer,
    )
    current_item = index.get_catalog_item("household/alice", "ozma-local", item_id)
    broken = root / "broken.mp4"
    broken.write_bytes(b"not a media file")
    with pytest.raises(subprocess.CalledProcessError):
        register_local_library(index, "household/alice", roots=(root,))
    after_failed_scan = index.get_catalog_item("household/alice", "ozma-local", item_id)
    assert after_failed_scan["freshness"] == "fresh"
    assert after_failed_scan["source_revision"] == current_item["source_revision"]
