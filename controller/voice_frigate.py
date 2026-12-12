"""Read scoped Frigate observations and resolve live camera views."""

import asyncio
from datetime import datetime
import math
from pathlib import Path
import re
from zoneinfo import ZoneInfo

import httpx
from yarl import URL

from .voice_display import PlaybackRejected, play
from .voice_media import VideoVariant, local_decoders, probe_video, rank_video


class FrigateError(RuntimeError):
    """A Frigate query failure safe to present to the operator."""


def api_origin(origin: str) -> URL:
    try:
        url = URL(origin)
        if (
            url.scheme not in {"http", "https"} or not url.host or url.user is not None
            or url.query_string or url.fragment or url.path != "/"
            or (url.scheme == "http" and url.host not in {"127.0.0.1", "localhost", "::1"})
        ):
            raise ValueError
    except ValueError:
        raise FrigateError("The configured Frigate address is invalid.") from None
    return url


async def show_camera(
    *, origin: str, name: str, socket: Path, stream: str | None = None,
    camera: str | None = None, frigate_origin: str = "", token: str = "",
    preferred_height: int = 720, codec: str | None = None, max_bitrate: int | None = None,
    declared: dict[str, VideoVariant] | None = None, allow_probe: bool = True,
) -> str:
    try:
        url = URL(origin)
        if (
            url.scheme != "rtsp" or url.host not in {"127.0.0.1", "localhost", "::1"}
            or url.user is not None or url.path != "/" or url.query_string or url.fragment
            or not re.fullmatch(r"[a-zA-Z0-9_-]+", stream or camera or "")
        ):
            raise ValueError
    except ValueError:
        raise FrigateError("The configured local Frigate restream is invalid.") from None
    routes = [stream] if stream else []
    advertised = {}
    detector = {}
    if not stream or not (declared and stream in declared):
        api = api_origin(frigate_origin)
        headers = {"Authorization": f"Bearer {token}"} if token else {}
        try:
            async with asyncio.timeout(5), httpx.AsyncClient(trust_env=False, headers=headers) as client:
                response = await client.get(str(api.with_path("/api/go2rtc/streams")))
                response.raise_for_status()
                advertised = response.json()
                if camera and any(name not in (declared or {}) for name in (camera, f"{camera}_sub")):
                    response = await client.get(str(api.with_path("/api/config")))
                    if response.is_success:
                        try:
                            detector = response.json().get("cameras", {}).get(camera, {})
                        except (ValueError, AttributeError):
                            pass
            if not isinstance(advertised, dict):
                raise ValueError
            if not stream:
                live = (detector.get("live") or {}).get("streams") or {}
                candidates = (camera, f"{camera}_sub", *live.values(), *(declared or {}))
                routes = list(dict.fromkeys(
                    candidate for candidate in candidates
                    if isinstance(candidate, str) and re.fullmatch(r"[a-zA-Z0-9_-]+", candidate)
                    and candidate in advertised
                ))
        except (httpx.HTTPError, TimeoutError, ValueError):
            raise FrigateError("I couldn't discover the configured camera's Frigate streams.") from None
        if not routes:
            raise FrigateError("Frigate has no advertised restream for that camera.")

    async def describe(route: str) -> VideoVariant | None:
        info = (declared or {}).get(route) or stream_metadata(route, advertised.get(route) or {}, detector, url)
        if info and (max_bitrate is None or info.bitrate):
            return info
        if allow_probe:
            return await probe_video(route, str(url.with_path(f"/{route}")))
        return None

    try:
        codecs, *probes = await asyncio.gather(
            local_decoders(), *(describe(route) for route in routes),
        )
    except (OSError, ValueError, TimeoutError):
        raise FrigateError("I couldn't determine the virtual display's video capabilities.") from None
    ranked = rank_video(
        (variant for variant in probes if variant is not None), codecs=codecs, height=preferred_height,
        codec=codec, max_bitrate=max_bitrate,
    )
    for variant in ranked:
        try:
            await play(socket, str(url.with_path(f"/{variant.id}")), live=True)
        except PlaybackRejected:
            continue
        quality = " in lower resolution" if variant.height < preferred_height else ""
        return f"Showing the {name} live feed{quality} on the virtual display."
    raise FrigateError("I couldn't start a camera stream compatible with the virtual display.")


def stream_metadata(route: str, stream: dict, camera: dict, restream: URL) -> VideoVariant | None:
    """Use advertised track data and dimensions tied to this exact input."""
    detect = camera.get("detect", {})
    detector_input = any(
        "detect" in source.get("roles", []) and source.get("path") == str(restream.with_path(f"/{route}"))
        for source in camera.get("ffmpeg", {}).get("inputs", [])
    )
    for producer in stream.get("producers", []):
        for track in producer.get("receivers", []):
            codec = track.get("codec") or {}
            if codec.get("codec_type") != "video" or not codec.get("codec_name"):
                continue
            width, height = codec.get("width"), codec.get("height")
            if not width or not height:
                if detector_input:
                    width, height = detect.get("width"), detect.get("height")
            if type(width) is int and width > 0 and type(height) is int and height > 0:
                bitrate = codec.get("bit_rate")
                return VideoVariant(route, codec["codec_name"], width, height, bitrate if type(bitrate) is int else 0)
    return None


async def last_person(
    *, origin: str, camera: str, location: str, timezone: ZoneInfo, zone: str | None = None,
    token: str = "",
) -> str:
    url = api_origin(origin)

    params = {"cameras": camera, "labels": "person", "limit": 1, "include_thumbnails": 0}
    if zone:
        params["zones"] = zone
    headers = {"Authorization": f"Bearer {token}"} if token else {}
    try:
        async with asyncio.timeout(5), httpx.AsyncClient(trust_env=False, headers=headers) as client:
            response = await client.get(str(url.with_path("/api/events")), params=params)
            response.raise_for_status()
            events = response.json()
        if not isinstance(events, list):
            raise ValueError
        if not events:
            return f"Frigate has no retained person detections {location}."
        event = events[0]
        if event.get("camera") != camera or event.get("label") != "person":
            raise ValueError
        if zone and zone not in (event.get("zones") or []):
            raise ValueError
        start = event["start_time"]
        if type(start) not in (int, float) or not math.isfinite(start) or start <= 0:
            raise ValueError
        detected = datetime.fromtimestamp(start, tz=timezone)
    except (httpx.HTTPError, TimeoutError, ValueError, KeyError, AttributeError, OverflowError, OSError):
        raise FrigateError("I couldn't verify the last person detection in Frigate.") from None

    # Frigate's event start is camera-level; zone membership is not an entry time.
    area = f" on the camera covering {location}" if zone else f" {location}"
    return f"Frigate last detected a person{area} at {detected:%-I:%M:%S %p on %B %-d, %Y} ({detected:%Z})."
