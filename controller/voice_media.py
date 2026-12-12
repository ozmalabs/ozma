"""Rank video representations against the local playback endpoint."""

import asyncio
from collections.abc import Iterable
from dataclasses import dataclass
import json
import re


@dataclass(frozen=True)
class VideoVariant:
    id: str
    codec: str
    width: int
    height: int
    bitrate: int = 0


def rank_video(
    variants: Iterable[VideoVariant], *, codecs: set[str], height: int,
    codec: str | None = None, max_bitrate: int | None = None,
) -> list[VideoVariant]:
    """Prefer sufficient native detail and avoid decoding unnecessary pixels."""
    eligible = [
        v for v in variants if v.codec in codecs and (not codec or v.codec == codec)
        and (max_bitrate is None or 0 < v.bitrate <= max_bitrate)
    ]
    return sorted(eligible, key=lambda v: (
        v.height < height, abs(v.height - height), v.bitrate or float("inf"), v.id,
    ))


async def _capture(*args: str) -> bytes:
    process = await asyncio.create_subprocess_exec(
        *args, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
    )
    try:
        async with asyncio.timeout(6):
            output, _ = await process.communicate()
    finally:
        if process.returncode is None:
            process.kill()
            await process.wait()
    if process.returncode:
        raise ValueError("Media probe failed")
    return output


async def local_decoders() -> set[str]:
    output = await _capture("mpv", "--no-config", "--vd=help")
    return set(re.findall(r"^\s*([a-z0-9_]+)\s+-", output.decode(), re.MULTILINE))


async def probe_video(id: str, url: str) -> VideoVariant | None:
    try:
        output = await _capture(
            "ffprobe", "-v", "error", "-rtsp_transport", "tcp", "-select_streams", "v:0",
            "-show_entries", "stream=codec_name,width,height,bit_rate", "-of", "json", url,
        )
        video = json.loads(output)["streams"][0]
        bitrate = str(video.get("bit_rate", "0"))
        return VideoVariant(
            id, video["codec_name"], video["width"], video["height"], int(bitrate) if bitrate.isdecimal() else 0,
        )
    except (ValueError, OSError, TimeoutError, IndexError, KeyError, TypeError):
        return None
