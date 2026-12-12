from pathlib import Path

import httpx
import pytest
from yarl import URL

from controller import voice_frigate
from controller.voice_media import VideoVariant, rank_video


@pytest.mark.asyncio
@pytest.mark.parametrize("main_works", [True, False])
async def test_camera_view_selects_main_and_reports_fallback(monkeypatch, main_works):
    client_type = httpx.AsyncClient
    routes = []

    def discover(request):
        if request.url.path == "/api/config":
            return httpx.Response(200, json={"cameras": {}})
        assert request.url.path == "/api/go2rtc/streams"
        return httpx.Response(200, json={"door_sub": {}, "other": {}, "door": {}})

    async def play(socket, url, *, live):
        assert live
        routes.append(url.rsplit("/", 1)[1])
        if routes[-1] == "door" and not main_works:
            raise voice_frigate.PlaybackRejected("Main unavailable")

    async def decoders():
        return {"hevc"}

    async def probe(route, url):
        width, height = (2560, 1440) if route == "door" else (704, 576)
        return VideoVariant(route, "hevc", width, height)

    monkeypatch.setattr(httpx, "AsyncClient", lambda **kwargs: client_type(
        transport=httpx.MockTransport(discover), **kwargs
    ))
    monkeypatch.setattr(voice_frigate, "play", play)
    monkeypatch.setattr(voice_frigate, "local_decoders", decoders)
    monkeypatch.setattr(voice_frigate, "probe_video", probe)
    reply = await voice_frigate.show_camera(
        origin="rtsp://127.0.0.1:8554", frigate_origin="http://127.0.0.1:5000",
        name="front door", camera="door", socket=Path("mpv.sock"),
    )
    assert routes == (["door"] if main_works else ["door", "door_sub"])
    assert ("lower resolution" in reply) is not main_works


def test_video_ranking_checks_codec_quality_and_bandwidth():
    variants = [
        VideoVariant("main", "hevc", 2560, 1440, 8000),
        VideoVariant("balanced", "h264", 1280, 720, 3000),
        VideoVariant("small", "h264", 704, 576, 1000),
    ]
    assert [v.id for v in rank_video(variants, codecs={"h264"}, height=720)] == ["balanced", "small"]
    assert [v.id for v in rank_video(variants, codecs={"h264", "hevc"}, height=1440, max_bitrate=2000)] == ["small"]


def test_detector_dimensions_only_apply_to_the_matching_input():
    stream = {"producers": [{"receivers": [{"codec": {"codec_type": "video", "codec_name": "hevc"}}]}]}
    camera = {
        "detect": {"width": 704, "height": 576},
        "ffmpeg": {"inputs": [{"roles": ["detect"], "path": "rtsp://127.0.0.1:8554/door_sub"}]},
    }
    origin = URL("rtsp://127.0.0.1:8554")
    assert voice_frigate.stream_metadata("door", stream, camera, origin) is None
    assert voice_frigate.stream_metadata("door_sub", stream, camera, origin) == VideoVariant(
        "door_sub", "hevc", 704, 576,
    )
