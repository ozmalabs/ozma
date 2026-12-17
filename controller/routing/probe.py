# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Bounded local ffprobe adapter for media-format and track evidence."""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
from fractions import Fraction
import json
import os
from pathlib import Path
import re
import selectors
import shutil
import subprocess
import time
from typing import Any

from .formats import (
    AudioFormat,
    EvidenceBasis,
    MediaPresentationFormat,
    PropertyEvidence,
    SubtitleFormat,
    VideoFormat,
)


MAX_PROBE_OUTPUT_BYTES = 2 * 1024 * 1024


def probe_av1_rfc6381_codec(path: str | Path, *, timeout_seconds: float = 5.0) -> str | None:
    """Return the exact AV1 RFC 6381 codec string from the sequence header."""
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        return None
    try:
        output = run_bounded_output([
            ffmpeg, "-hide_banner", "-loglevel", "verbose", "-i", str(path),
            "-map", "0:v:0", "-c:v", "copy", "-bsf:v", "trace_headers",
            "-frames:v", "1", "-f", "null", "-",
        ], timeout_seconds, max_output_bytes=256 * 1024, merge_stderr=True).decode(
            "utf-8", errors="replace",
        )
    except (ProbeError, OSError):
        return None

    def first_value(field: str) -> int | None:
        match = re.search(rf"\b{re.escape(field)}\s+[^\n=]*=\s*(\d+)\s*=", output)
        if match is None:
            # FFmpeg trace_headers has emitted both `field = 0 = 000` and
            # `field 000 = 0` layouts. In the latter, the leading bit string
            # is the parsed field width and the decimal value follows `=`.
            match = re.search(
                rf"\b{re.escape(field)}\s+[01]+\s*=\s*(\d+)\b", output,
            )
        if match is None:
            match = re.search(rf"\b{re.escape(field)}\s+[^\n=]*=\s*(\d+)\b", output)
        return int(match.group(1)) if match else None

    profile = first_value("seq_profile")
    level = first_value("seq_level_idx[0]")
    tier = first_value("seq_tier[0]")
    high_bitdepth = first_value("high_bitdepth")
    twelve_bit = first_value("twelve_bit")
    if tier is None and level is not None and level <= 7:
        tier = 0
    if twelve_bit is None and high_bitdepth == 0:
        twelve_bit = 0
    if (
        profile not in {0, 1, 2} or level is None or not 0 <= level <= 23
        or tier not in {0, 1} or high_bitdepth not in {0, 1}
    ):
        return None
    bit_depth = 12 if high_bitdepth and twelve_bit == 1 else 10 if high_bitdepth else 8
    return f"av01.{profile}.{level:02}{'H' if tier else 'M'}.{bit_depth:02}"


class ProbeError(RuntimeError):
    """The local probe could not produce a bounded, valid media description."""


def run_bounded_output(
    args: list[str], timeout_seconds: float, *, max_output_bytes: int = MAX_PROBE_OUTPUT_BYTES,
    merge_stderr: bool = False,
) -> bytes:
    """Capture bounded subprocess output without a shell or unbounded buffering."""
    try:
        process = subprocess.Popen(
            args,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT if merge_stderr else subprocess.DEVNULL,
            shell=False,
        )
    except OSError as exc:
        raise ProbeError("Subprocess could not be started.") from exc
    assert process.stdout is not None
    output = bytearray()
    deadline = time.monotonic() + timeout_seconds
    selector = selectors.DefaultSelector()
    selector.register(process.stdout, selectors.EVENT_READ)
    try:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not selector.select(remaining):
                raise ProbeError("Subprocess exceeded its time limit.")
            chunk = os.read(process.stdout.fileno(), min(65536, max_output_bytes + 1 - len(output)))
            if not chunk:
                break
            output.extend(chunk)
            if len(output) > max_output_bytes:
                raise ProbeError("Subprocess response exceeded the size limit.")
        try:
            return_code = process.wait(timeout=max(0.0, deadline - time.monotonic()))
        except subprocess.TimeoutExpired as exc:
            raise ProbeError("Subprocess exceeded its time limit.") from exc
        if return_code != 0:
            raise ProbeError("ffprobe could not inspect the media source.")
        return bytes(output)
    finally:
        selector.close()
        if process.poll() is None:
            process.kill()
            process.wait()
        process.stdout.close()


def _ratio(value: Any) -> float | None:
    try:
        ratio = Fraction(str(value))
    except (ValueError, ZeroDivisionError, TypeError):
        return None
    return float(ratio) if ratio.denominator else None


def _int(value: Any) -> int | None:
    try:
        return int(value)
    except (TypeError, ValueError):
        return None


def _boolean(value: Any) -> bool | None:
    if isinstance(value, bool):
        return value
    if value in (0, 1):
        return bool(value)
    if isinstance(value, str):
        normalized = value.strip().casefold()
        if normalized in {"true", "yes", "1"}:
            return True
        if normalized in {"false", "no", "0"}:
            return False
    return None


def _pixel_depth(pixel_format: str | None) -> int | None:
    if not pixel_format:
        return None
    match = re.search(r"p(\d+)(?:le|be)?$", pixel_format)
    if match:
        return int(match[1])
    if pixel_format.endswith(("24le", "24be")):
        return 8
    if pixel_format.endswith(("48le", "48be")):
        return 16
    if pixel_format.endswith(("64le", "64be")):
        return 16
    if pixel_format.startswith(("yuv420p", "yuv422p", "yuv444p", "yuvj")):
        return 8
    return None


def _pixel_chroma(pixel_format: str | None) -> str | None:
    if not pixel_format:
        return None
    for prefix, chroma in (("yuv420", "4:2:0"), ("yuvj420", "4:2:0"),
                           ("yuv422", "4:2:2"), ("yuvj422", "4:2:2"),
                           ("yuv444", "4:4:4"), ("yuvj444", "4:4:4")):
        if pixel_format.startswith(prefix):
            return chroma
    return None


def _sample_depth(sample_format: str | None) -> int | None:
    if not sample_format:
        return None
    match = re.search(r"(\d+)", sample_format)
    if match:
        return int(match[1])
    if sample_format.startswith("u8"):
        return 8
    if sample_format.startswith("flt"):
        return 32
    if sample_format.startswith("dbl"):
        return 64
    return None


def _sample_type(sample_format: str | None) -> str | None:
    if sample_format and sample_format.startswith(("flt", "dbl")):
        return "float"
    if sample_format and sample_format.startswith(("s", "u")):
        return "int"
    return None


def _field_evidence(
    values: dict[str, Any], *, source: str, observed_at: datetime, expires_at: datetime,
    inferred: set[str] | None = None,
) -> dict[str, PropertyEvidence]:
    inferred = inferred or set()
    return {
        name: PropertyEvidence(
            basis=EvidenceBasis.inferred if name in inferred else EvidenceBasis.probed,
            source=source,
            observed_at=observed_at.isoformat().replace("+00:00", "Z"),
            expires_at=expires_at.isoformat().replace("+00:00", "Z"),
        )
        for name, value in values.items()
        if value is not None
    }


def parse_ffprobe_document(
    document: dict[str, Any], *, source_revision: str,
    observed_at: datetime, evidence_ttl: timedelta = timedelta(hours=24),
) -> MediaPresentationFormat:
    """Convert ffprobe JSON to typed media tracks and bounded field evidence."""
    if observed_at.tzinfo is None or observed_at.utcoffset() is None:
        raise ValueError("Probe observation time must include a timezone.")
    if evidence_ttl <= timedelta(0):
        raise ValueError("Evidence lifetime must be positive.")
    streams = document.get("streams")
    if not isinstance(streams, list):
        raise ProbeError("ffprobe response has no stream list")
    # Some demuxers expose HDR metadata only as side data on decoded frames.
    # Merge the bounded first-frame probe into private stream copies.
    streams = [dict(stream) if isinstance(stream, dict) else stream for stream in streams]
    stream_by_index = {stream.get("index"): stream for stream in streams if isinstance(stream, dict)}
    frames = document.get("frames")
    if isinstance(frames, list):
        for frame in frames:
            if not isinstance(frame, dict) or not isinstance(frame.get("side_data_list"), list):
                continue
            stream = stream_by_index.get(_int(frame.get("stream_index")))
            if stream is None:
                continue
            side_data = [dict(item) if isinstance(item, dict) else item
                         for item in (stream.get("side_data_list") or [])]
            indexes = {
                str(item.get("side_data_type")): index for index, item in enumerate(side_data)
                if isinstance(item, dict)
            }
            for item in frame["side_data_list"]:
                if not isinstance(item, dict):
                    continue
                kind = str(item.get("side_data_type"))
                if kind in indexes:
                    side_data[indexes[kind]].update(item)
                else:
                    indexes[kind] = len(side_data)
                    side_data.append(dict(item))
            stream["side_data_list"] = side_data
    expires_at = observed_at + evidence_ttl
    evidence_source = "ffprobe"
    video_streams = [
        stream for stream in streams
        if isinstance(stream, dict) and stream.get("codec_type") == "video"
        and not (stream.get("disposition") or {}).get("attached_pic", 0)
    ]
    default_video = next(
        (stream for stream in video_streams if (stream.get("disposition") or {}).get("default", 0)),
        video_streams[0] if video_streams else None,
    )
    video = None
    if default_video:
        stream = default_video
        side_data = [item for item in stream.get("side_data_list", []) if isinstance(item, dict)]
        mastering = next((item for item in side_data if "mastering display" in str(item.get("side_data_type", "")).casefold()), None)
        content_light = next((item for item in side_data if "content light" in str(item.get("side_data_type", "")).casefold()), None)
        dolby_vision = next((item for item in side_data if "dovi" in str(item.get("side_data_type", "")).casefold()), None)
        pixel_format = stream.get("pix_fmt")
        width, height = _int(stream.get("width")), _int(stream.get("height"))
        fps = _ratio(stream.get("avg_frame_rate")) or _ratio(stream.get("r_frame_rate"))
        bit_depth = _int(stream.get("bits_per_raw_sample")) or _pixel_depth(pixel_format)
        chroma = _pixel_chroma(pixel_format)
        bitrate = _int(stream.get("bit_rate"))
        color_transfer = stream.get("color_transfer")
        dv_profile = _int((dolby_vision or {}).get("dv_profile") or (dolby_vision or {}).get("profile"))
        dv_level = _int((dolby_vision or {}).get("dv_level") or stream.get("dv_level"))
        dv_compatibility_id = _int(
            (dolby_vision or {}).get("dv_bl_signal_compatibility_id")
            if (dolby_vision or {}).get("dv_bl_signal_compatibility_id") is not None
            else stream.get("dv_bl_signal_compatibility_id")
        )
        dv_rpu_present = _boolean(
            (dolby_vision or {}).get("rpu_present")
            if (dolby_vision or {}).get("rpu_present") is not None
            else stream.get("rpu_present")
        )
        dv_base_layer_present = _boolean(
            (dolby_vision or {}).get("bl_present")
            if (dolby_vision or {}).get("bl_present") is not None
            else stream.get("bl_present")
        )
        dv_enhancement_layer_present = _boolean(
            (dolby_vision or {}).get("el_present")
            if (dolby_vision or {}).get("el_present") is not None
            else stream.get("el_present")
        )
        hdr_format = "dolby_vision" if dolby_vision and dv_profile is not None else None
        if hdr_format is None and color_transfer == "smpte2084" and mastering:
            hdr_format = "hdr10"
        sdr_transfer = color_transfer in {
            "bt709", "gamma22", "gamma28", "smpte170m", "smpte240m",
            "iec61966-2-1",
        }
        declared_sdr = (
            hdr_format is None and dv_profile is None and not mastering
            and not content_light and sdr_transfer
        )
        raw_values = {
            "codec": stream.get("codec_name"),
            "width": width,
            "height": height,
            "framerate": fps,
            "bit_depth": bit_depth,
            "chroma_subsampling": chroma,
            "bitrate_bps": bitrate,
            "profile": stream.get("profile"),
            "level": _int(stream.get("level")),
            "pixel_format": pixel_format,
            "color_primaries": stream.get("color_primaries"),
            "transfer_characteristics": color_transfer,
            "matrix_coefficients": stream.get("color_space"),
            "color_range": stream.get("color_range"),
            "hdr_format": hdr_format,
            "hdr": True if hdr_format else False if declared_sdr else None,
            "dolby_vision_profile": dv_profile,
            "dolby_vision_level": dv_level,
            "dolby_vision_compatibility_id": dv_compatibility_id,
            "dolby_vision_rpu_present": dv_rpu_present,
            "dolby_vision_base_layer_present": dv_base_layer_present,
            "dolby_vision_enhancement_layer_present": dv_enhancement_layer_present,
            "mastering_display": mastering,
            "content_light": content_light,
        }
        video = VideoFormat(
            codec=raw_values["codec"] or "unknown",
            width=width or 0,
            height=height or 0,
            framerate=fps or 0.0,
            bit_depth=bit_depth or 8,
            chroma_subsampling=chroma,
            bitrate_bps=bitrate,
            profile=raw_values["profile"],
            level=raw_values["level"],
            pixel_format=pixel_format,
            color_primaries=raw_values["color_primaries"],
            transfer_characteristics=color_transfer,
            matrix_coefficients=raw_values["matrix_coefficients"],
            color_range=raw_values["color_range"],
            hdr_format=hdr_format,
            dolby_vision_profile=dv_profile,
            dolby_vision_level=dv_level,
            dolby_vision_compatibility_id=dv_compatibility_id,
            dolby_vision_rpu_present=dv_rpu_present,
            dolby_vision_base_layer_present=dv_base_layer_present,
            dolby_vision_enhancement_layer_present=dv_enhancement_layer_present,
            mastering_display=mastering,
            content_light=content_light,
            hdr=True if hdr_format else False if declared_sdr else None,
            evidence=_field_evidence(
                raw_values, source=evidence_source, observed_at=observed_at,
                expires_at=expires_at,
                inferred={"hdr", "hdr_format", "chroma_subsampling"}
                | ({"bit_depth"} if _int(stream.get("bits_per_raw_sample")) is None and bit_depth else set()),
            ),
        )

    audio_tracks = []
    subtitles = []
    for stream in streams:
        if not isinstance(stream, dict):
            continue
        tags = stream.get("tags") or {}
        disposition = stream.get("disposition") or {}
        if stream.get("codec_type") == "audio":
            sample_rate = _int(stream.get("sample_rate"))
            channels = _int(stream.get("channels"))
            bitrate = _int(stream.get("bit_rate"))
            sample_format = stream.get("sample_fmt")
            bit_depth = _int(stream.get("bits_per_raw_sample")) or _sample_depth(sample_format)
            sample_type = _sample_type(sample_format)
            track_values = {
                "codec": stream.get("codec_name"),
                "profile": stream.get("profile"),
                "sample_rate": sample_rate,
                "channels": channels,
                "bit_depth": bit_depth,
                "sample_format": sample_type,
                "channel_layout": stream.get("channel_layout"),
                "bitrate_bps": bitrate,
                "language": tags.get("language"),
                "role": "commentary" if disposition.get("comment") else None,
                "default": bool(disposition["default"]) if "default" in disposition else None,
                "stream_index": _int(stream.get("index")),
            }
            audio_tracks.append(AudioFormat(
                codec=track_values["codec"] or "unknown",
                profile=track_values["profile"],
                sample_rate=sample_rate or 0,
                channels=channels or 0,
                bit_depth=bit_depth or 16,
                sample_format=sample_type,
                channel_layout=track_values["channel_layout"],
                bitrate_bps=bitrate,
                language=track_values["language"],
                role=track_values["role"],
                default=track_values["default"],
                stream_index=track_values["stream_index"],
                evidence=_field_evidence(
                    track_values, source=evidence_source, observed_at=observed_at,
                    expires_at=expires_at,
                    inferred={"sample_format", "bit_depth"}
                    | ({"role"} if track_values["role"] is not None else set()),
                ),
            ))
        elif stream.get("codec_type") == "subtitle":
            codec = stream.get("codec_name")
            image_codecs = {"dvd_subtitle", "dvb_subtitle", "hdmv_pgs_subtitle", "xsub"}
            text_codecs = {"subrip", "srt", "ass", "ssa", "webvtt", "mov_text", "text"}
            kind = "image" if codec in image_codecs else "text" if codec in text_codecs else None
            forced = bool(disposition["forced"]) if "forced" in disposition else None
            hearing_impaired = bool(disposition["hearing_impaired"]) if "hearing_impaired" in disposition else None
            role = "forced" if forced else "SDH" if hearing_impaired else None
            values = {
                "codec": codec,
                "kind": kind,
                "language": tags.get("language"),
                "forced": forced,
                "hearing_impaired": hearing_impaired,
                "default": bool(disposition["default"]) if "default" in disposition else None,
                "stream_index": _int(stream.get("index")),
                "role": role,
            }
            subtitles.append(SubtitleFormat(
                codec=codec,
                kind=kind,
                language=values["language"],
                role=role,
                forced=forced,
                hearing_impaired=hearing_impaired,
                default=values["default"],
                stream_index=values["stream_index"],
                evidence=_field_evidence(
                    values, source=evidence_source, observed_at=observed_at,
                    expires_at=expires_at,
                    inferred={"kind", "role"},
                ),
            ))

    format_info = document.get("format") or {}
    container = format_info.get("format_name") if isinstance(format_info, dict) else None
    duration = _ratio(format_info.get("duration")) if isinstance(format_info, dict) else None
    duration_ms = int(duration * 1000) if duration is not None and duration >= 0 else None
    presentation_facts = {"container": container, "duration_ms": duration_ms}
    return MediaPresentationFormat(
        container=container,
        video=video,
        audio_tracks=audio_tracks,
        subtitle_tracks=subtitles,
        duration_ms=duration_ms,
        source_revision=source_revision,
        evidence=_field_evidence(
            presentation_facts,
            source=evidence_source,
            observed_at=observed_at,
            expires_at=expires_at,
        ),
    )


def probe_local_file(
    path: str | Path,
    *,
    ffprobe: str | None = None,
    timeout_seconds: float = 15.0,
    evidence_ttl: timedelta = timedelta(hours=24),
    now: datetime | None = None,
) -> MediaPresentationFormat:
    """Probe one local file without a shell and return time-bounded evidence."""
    media_path = Path(path)
    ffprobe = ffprobe or os.environ.get("OZMA_FFPROBE", "ffprobe")
    if timeout_seconds <= 0 or evidence_ttl <= timedelta(0):
        raise ValueError("Probe timeout and evidence lifetime must be positive.")
    observed_at = now or datetime.now(timezone.utc)
    if observed_at.tzinfo is None or observed_at.utcoffset() is None:
        raise ValueError("Probe observation time must include a timezone.")
    try:
        stat = media_path.stat()
        if not media_path.is_file():
            raise ProbeError("Media source is not a regular file.")
    except OSError as exc:
        raise ProbeError("Media source is not accessible.") from exc
    try:
        output = run_bounded_output(
            [ffprobe, "-v", "error", "-show_streams", "-show_format", "-of", "json", str(media_path)],
            timeout_seconds,
            max_output_bytes=MAX_PROBE_OUTPUT_BYTES,
        )
        document = json.loads(output)
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ProbeError("ffprobe returned invalid JSON.") from exc
    if not isinstance(document, dict):
        raise ProbeError("ffprobe response must be a JSON object.")
    streams = document.get("streams")
    video_streams = [
        isinstance(stream, dict) and stream.get("codec_type") == "video"
        and not (stream.get("disposition") or {}).get("attached_pic", 0)
        for stream in streams
    ] if isinstance(streams, list) else []
    video_indexes = [index for index, is_video in enumerate(video_streams) if is_video]
    if video_indexes:
        preferred = next((
            index for index in video_indexes
            if (streams[index].get("disposition") or {}).get("default", 0)
        ), video_indexes[0])
        selected_video = video_indexes.index(preferred)
        try:
            frame_output = run_bounded_output(
                [ffprobe, "-v", "error", "-select_streams", f"v:{selected_video}", "-show_frames",
                 "-read_intervals", "%+#1", "-show_entries", "frame=stream_index,side_data_list",
                 "-of", "json", str(media_path)],
                timeout_seconds,
                max_output_bytes=MAX_PROBE_OUTPUT_BYTES,
            )
            frame_document = json.loads(frame_output)
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise ProbeError("ffprobe returned invalid frame metadata JSON.") from exc
        if not isinstance(frame_document, dict):
            raise ProbeError("ffprobe frame metadata must be a JSON object.")
        document["frames"] = frame_document.get("frames", [])
    try:
        after = media_path.stat()
    except OSError as exc:
        raise ProbeError("Media source changed or disappeared during probing.") from exc
    if (after.st_size, after.st_mtime_ns) != (stat.st_size, stat.st_mtime_ns):
        raise ProbeError("Media source changed during probing; probe it again for a stable revision.")
    revision = f"size:{stat.st_size}:mtime_ns:{stat.st_mtime_ns}"
    return parse_ffprobe_document(
        document,
        source_revision=revision,
        observed_at=observed_at,
        evidence_ttl=evidence_ttl,
    )
