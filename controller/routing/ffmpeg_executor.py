# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Staged FFmpeg materialization for the initial verified transform set."""

from __future__ import annotations

from dataclasses import dataclass
from collections import Counter
from fractions import Fraction
from pathlib import Path
import os
import math
import json
import re
import shutil
import subprocess
import tempfile
import unicodedata
from typing import Any

from .formats import (
    AudioFormat,
    EvidenceFreshness,
    Format,
    MediaPresentationFormat,
    MediaType,
    PropertyEvidence,
    EvidenceBasis,
    VideoFormat,
    check_required_properties,
    property_evidence_freshness,
)
from .probe import ProbeError, probe_local_file, run_bounded_output
from .ffmpeg_provider import FfmpegBuildInventory, discover_ffmpeg_build
from .transforms import TransformCapability, TransformEvidence, TransformPlan, same_format
try:
    from ..gpu_order import nvenc_child_environment
except ImportError:  # direct ``routing`` package execution
    from gpu_order import nvenc_child_environment


class FfmpegExecutionError(RuntimeError):
    """A transform could not be safely materialized and verified."""


def _verification_metadata(
    observed: MediaPresentationFormat, build_revision: str, operation: str,
    quality_loss: float,
) -> dict[str, Any]:
    evidence = observed.evidence.get("container")
    if evidence is None and observed.video is not None:
        evidence = observed.video.evidence.get("codec")
    if evidence is None:
        evidence = next((track.evidence.get("codec") for track in observed.audio_tracks
                         if track.evidence.get("codec") is not None), None)
    if evidence is None:
        evidence = next((track.evidence.get("codec") for track in observed.subtitle_tracks
                         if track.evidence.get("codec") is not None), None)
    if evidence is None or evidence.observed_at is None:
        raise FfmpegExecutionError("Verified transform output has no timestamped probe evidence.")
    at = evidence.observed_at
    return {
        "verification_evidence": PropertyEvidence(
            EvidenceBasis.measured, f"ffmpeg+ffprobe:{build_revision}:{operation}",
            observed_at=at,
        ),
        "verification_scope": f"local-file-sample:ffmpeg:{build_revision}",
        "latency_evidence": PropertyEvidence(
            EvidenceBasis.declared, f"verifier-argument:estimated-latency-ms:{build_revision}",
            observed_at=at,
        ),
        "quality_loss_evidence": (
            PropertyEvidence(
                EvidenceBasis.declared, f"verifier-argument:quality-loss:{build_revision}",
                observed_at=at,
            ) if quality_loss > 0 else None
        ),
    }


@dataclass(frozen=True)
class FfmpegExecutionResult:
    output_path: Path
    observed: MediaPresentationFormat
    verified_steps: int
    build_revision: str


@dataclass(frozen=True)
class VerifiedFfmpegTransform:
    capability: TransformCapability
    observed_output: MediaPresentationFormat
    av_sync_drift_ms: float | None = None


_VIDEO_ENCODERS = {
    "h264": "libx264",
    "hevc": "libx265",
    "h265": "libx265",
    "av1": "libsvtav1",
    "vp9": "libvpx-vp9",
    "mpeg4": "mpeg4",
    "mjpeg": "mjpeg",
}
_NVENC_VIDEO_ENCODERS = {
    "h264": "h264_nvenc",
    "hevc": "hevc_nvenc",
    "h265": "hevc_nvenc",
}
_AUDIO_ENCODERS = {
    "aac": "aac",
    "ac3": "ac3",
    "eac3": "eac3",
    "flac": "flac",
    "mp3": "libmp3lame",
    "opus": "libopus",
    "vorbis": "libvorbis",
    "pcm": "pcm_s16le",
}
_SUBTITLE_ENCODERS = {
    "subrip": "srt", "srt": "srt", "ass": "ass", "ssa": "ass",
    "webvtt": "webvtt", "vtt": "webvtt",
}
_MUXERS = {
    "mp4": "mp4",
    "m4v": "mp4",
    "mov": "mov",
    "mkv": "matroska",
    "matroska": "matroska",
    "webm": "webm",
    "ts": "mpegts",
    "mpegts": "mpegts",
    "srt": "srt", "ass": "ass", "ssa": "ssa",
    "vtt": "webvtt", "webvtt": "webvtt",
}
_COLOR_PRIMARIES = {
    "bt709": "bt709", "bt470bg": "bt470bg", "smpte170m": "smpte170m",
    "smpte240m": "smpte240m", "bt2020": "bt2020",
}
_COLOR_TRANSFERS = {
    "bt709": "bt709", "gamma22": "gamma22", "gamma28": "gamma28",
    "smpte170m": "smpte170m", "smpte240m": "smpte240m",
    "iec61966-2-1": "iec61966-2-1", "smpte2084": "smpte2084",
}
_COLOR_MATRICES = {
    "bt709": "bt709", "bt470bg": "bt470bg", "smpte170m": "smpte170m",
    "smpte240m": "smpte240m", "bt2020nc": "bt2020nc",
}
_COLOR_RANGES = {"tv": "tv", "mpeg": "tv", "pc": "pc", "jpeg": "pc"}


def _colorspace_filter(video: VideoFormat) -> str:
    """Materialize a deliberately narrow SDR 8-bit YUV color conversion."""
    if (
        video.hdr is not False or video.hdr_format is not None
        or video.dolby_vision_profile is not None or video.mastering_display
        or video.content_light or video.bit_depth != 8
        or video.pixel_format != "yuv420p"
    ):
        raise FfmpegExecutionError("Color conversion currently supports only known SDR 8-bit yuv420p.")
    try:
        primaries = _COLOR_PRIMARIES[video.color_primaries or ""]
        transfer = _COLOR_TRANSFERS[video.transfer_characteristics or ""]
        matrix = _COLOR_MATRICES[video.matrix_coefficients or ""]
        color_range = _COLOR_RANGES[video.color_range or ""]
    except KeyError as exc:
        raise FfmpegExecutionError("Color conversion requires a supported, explicit color contract.") from exc
    return (
        f"colorspace=space={matrix}:primaries={primaries}:trc={transfer}:"
        f"range={color_range}:format=yuv420p"
    )


def _codec_matches(expected: str, observed: str) -> bool:
    aliases = {
        "h265": "hevc", "hevc": "hevc", "h264": "h264",
        "ssa": "ass", "ass": "ass",
    }
    expected, observed = expected.casefold(), observed.casefold()
    if expected == "pcm":
        return observed.startswith("pcm_")
    return aliases.get(expected, expected) == aliases.get(observed, observed)


def _required_fields(expected: Format) -> tuple[Any, dict[str, Any]]:
    if expected.media_type == MediaType.video and expected.video is not None:
        target: VideoFormat = expected.video
        required = {"bit_depth": target.bit_depth}
        for key in (
            "width", "height", "profile", "level", "pixel_format", "color_primaries",
            "transfer_characteristics", "matrix_coefficients", "color_range", "hdr",
            "hdr_format", "dolby_vision_profile", "mastering_display", "content_light",
            "chroma_subsampling",
        ):
            value = getattr(target, key)
            if value is not None and (key not in {"width", "height"} or value > 0):
                required[key] = value
        return target, required
    if expected.media_type == MediaType.audio and expected.audio is not None:
        target: AudioFormat = expected.audio
        required = {
            "sample_rate": target.sample_rate,
            "channels": target.channels,
        }
        if target.codec.casefold() in {"pcm", "flac"}:
            required["bit_depth"] = target.bit_depth
        for key in ("profile", "channel_layout"):
            value = getattr(target, key)
            if value is not None:
                required[key] = value
        return target, required
    if expected.media_type == MediaType.subtitle and expected.subtitle is not None:
        target = expected.subtitle
        return target, {"codec": target.codec}
    raise FfmpegExecutionError("FFmpeg executor supports only concrete video, audio, or subtitle formats.")


def _scaled_hdr_integer(value: Any, scale: int, field: str) -> int:
    try:
        number = Fraction(str(value)) * scale
    except (ValueError, ZeroDivisionError, TypeError) as exc:
        raise FfmpegExecutionError(f"HDR10 {field} metadata is missing or malformed.") from exc
    if number.denominator != 1 or number < 0:
        raise FfmpegExecutionError(f"HDR10 {field} metadata is outside the supported representation.")
    return number.numerator


def _x265_hdr10_params(video: VideoFormat) -> str:
    """Encode an explicit HDR10 mastering/content-light contract with libx265."""
    if (
        video.codec.casefold() not in {"hevc", "h265"}
        or video.hdr is not True or video.hdr_format != "hdr10"
        or video.bit_depth != 10 or video.pixel_format != "yuv420p10le"
        or video.color_primaries != "bt2020"
        or video.transfer_characteristics != "smpte2084"
        or video.matrix_coefficients != "bt2020nc"
    ):
        raise FfmpegExecutionError("HDR10 encoding currently requires 10-bit HEVC Main 10 with explicit BT.2020/PQ.")
    mastering = video.mastering_display
    light = video.content_light
    if not isinstance(mastering, dict) or not isinstance(light, dict):
        raise FfmpegExecutionError("HDR10 encoding requires mastering-display and content-light metadata.")
    coordinates = []
    for color in ("green", "blue", "red"):
        x = _scaled_hdr_integer(mastering.get(f"{color}_x"), 50_000, f"{color}_x")
        y = _scaled_hdr_integer(mastering.get(f"{color}_y"), 50_000, f"{color}_y")
        coordinates.append(f"{color[0].upper()}({x},{y})")
    white_x = _scaled_hdr_integer(mastering.get("white_point_x"), 50_000, "white_point_x")
    white_y = _scaled_hdr_integer(mastering.get("white_point_y"), 50_000, "white_point_y")
    minimum = _scaled_hdr_integer(mastering.get("min_luminance"), 10_000, "min_luminance")
    maximum = _scaled_hdr_integer(mastering.get("max_luminance"), 10_000, "max_luminance")
    max_content = _scaled_hdr_integer(light.get("max_content"), 1, "max_content")
    max_average = _scaled_hdr_integer(light.get("max_average"), 1, "max_average")
    if min(max_content, max_average, maximum) <= 0 or minimum > maximum:
        raise FfmpegExecutionError("HDR10 luminance metadata is outside supported bounds.")
    master_display = "".join(coordinates) + f"WP({white_x},{white_y})L({maximum},{minimum})"
    return f"hdr10=1:repeat-headers=1:master-display={master_display}:max-cll={max_content},{max_average}"


def _hdr10_tone_map_filter(video: VideoFormat) -> str:
    if (
        video.hdr is not False or video.hdr_format is not None
        or video.dolby_vision_profile is not None or video.mastering_display or video.content_light
        or video.bit_depth != 8 or video.pixel_format != "yuv420p"
        or video.color_primaries != "bt709" or video.transfer_characteristics != "bt709"
        or video.matrix_coefficients != "bt709" or video.color_range not in {"tv", "mpeg"}
        or video.width <= 0 or video.height <= 0
    ):
        raise FfmpegExecutionError("HDR10 tone mapping currently requires an explicit BT.709 8-bit yuv420p target.")
    return (
        "zscale=transfer=linear:npl=100,format=gbrpf32le,"
        "tonemap=tonemap=hable:desat=0,"
        "colorspace=iall=bt2020:all=bt709:itrc=linear:trc=bt709:range=tv,format=yuv420p"
    )


def _verify_expected_format(expected: Format, observed: MediaPresentationFormat) -> None:
    target, required = _required_fields(expected)
    if expected.media_type == MediaType.video:
        actual = observed.video
        if actual is None or not _codec_matches(target.codec, actual.codec):
            raise FfmpegExecutionError("Probed video codec does not match the declared format.")
    elif expected.media_type == MediaType.audio:
        actual = next(iter(observed.audio_tracks), None)
        if actual is None or not _codec_matches(target.codec, actual.codec):
            raise FfmpegExecutionError("Probed audio codec does not match the declared format.")
    else:
        actual = next(iter(observed.subtitle_tracks), None)
        if actual is None or not _codec_matches(target.codec, actual.codec):
            raise FfmpegExecutionError("Probed subtitle codec does not match the declared format.")
    if property_evidence_freshness(actual, "codec") != EvidenceFreshness.fresh:
        raise FfmpegExecutionError("Probed output codec lacks fresh evidence.")
    result = check_required_properties(actual, required)
    if not result.satisfied:
        raise FfmpegExecutionError("Probed output does not satisfy the planned format: " + "; ".join(result.violations))
    if expected.media_type == MediaType.video and target.framerate > 0:
        if property_evidence_freshness(actual, "framerate") != EvidenceFreshness.fresh:
            raise FfmpegExecutionError("Probed output frame rate lacks fresh evidence.")
        if abs(actual.framerate - target.framerate) > 0.05:
            raise FfmpegExecutionError("Probed output frame rate does not match the planned format.")
    if expected.media_type == MediaType.video and expected.subtitle_tracks is not None:
        def signature(track: Any) -> tuple[Any, ...]:
            return (
                track.stream_index, track.codec, track.kind, track.language,
                track.role, track.forced, track.hearing_impaired,
            )
        declared = Counter(signature(track) for track in expected.subtitle_tracks)
        reported = Counter(signature(track) for track in observed.subtitle_tracks)
        if declared != reported:
            raise FfmpegExecutionError("Probed subtitle tracks do not match the declared video format bundle.")
        if expected.selected_subtitle_stream_index is not None:
            selected = next((
                track for track in observed.subtitle_tracks
                if track.stream_index == expected.selected_subtitle_stream_index
            ), None)
            if selected is None:
                raise FfmpegExecutionError("Selected subtitle stream is absent from the probed video source.")
            selection = check_required_properties(
                selected,
                {
                    "codec": selected.codec,
                    "kind": selected.kind,
                    "stream_index": expected.selected_subtitle_stream_index,
                },
            )
            if not selection.satisfied:
                raise FfmpegExecutionError("Selected subtitle track lacks fresh probe evidence: " + "; ".join(selection.violations))


def _subtitle_packet_signature(
    path: Path, codec: str, ffprobe: str, timeout_seconds: float,
    subtitle_ordinal: int = 0,
) -> list[tuple[float, float, str]]:
    try:
        raw = run_bounded_output(
            [ffprobe, "-v", "error", "-select_streams", f"s:{subtitle_ordinal}", "-show_packets",
             "-show_data", "-of", "json", str(path)],
            timeout_seconds,
        )
        document = json.loads(raw)
    except (ProbeError, json.JSONDecodeError) as exc:
        raise FfmpegExecutionError("Could not inspect subtitle cue packets.") from exc
    packets = document.get("packets")
    if not isinstance(packets, list) or not packets:
        raise FfmpegExecutionError("Subtitle conversion produced no timed cue packets.")
    signature: list[tuple[float, float, str]] = []
    for packet in packets:
        try:
            start = float(packet["pts_time"])
            duration = float(packet["duration_time"])
            dump = packet["data"]
        except (KeyError, TypeError, ValueError) as exc:
            raise FfmpegExecutionError("Subtitle cue lacks timestamp, duration, or payload evidence.") from exc
        if not math.isfinite(start) or not math.isfinite(duration) or duration <= 0:
            raise FfmpegExecutionError("Subtitle cue has an invalid timestamp or duration.")
        payload = bytearray()
        for line in str(dump).splitlines():
            if ":" not in line:
                continue
            hex_part = line.split(":", 1)[1].split("  ", 1)[0]
            for group in hex_part.split():
                if len(group) % 2 or not re.fullmatch(r"[0-9a-fA-F]+", group):
                    break
                payload.extend(bytes.fromhex(group))
        if not payload:
            raise FfmpegExecutionError("Subtitle cue payload could not be decoded from ffprobe evidence.")
        text = payload.decode("utf-8", errors="replace")
        if codec.casefold() in {"ass", "ssa"} and text.count(",") >= 8:
            text = text.split(",", 8)[8]
        text = unicodedata.normalize("NFC", text.replace("\\N", "\n").replace("\\n", "\n"))
        signature.append((start, duration, text.rstrip("\r\n")))
    return signature


def _verify_subtitle_cue_preservation(
    source: Path, output: Path, source_codec: str, output_codec: str,
    ffprobe: str, timeout_seconds: float,
) -> None:
    source_cues = _subtitle_packet_signature(source, source_codec, ffprobe, timeout_seconds)
    output_cues = _subtitle_packet_signature(output, output_codec, ffprobe, timeout_seconds)
    if len(source_cues) != len(output_cues):
        raise FfmpegExecutionError("Subtitle conversion changed the number of timed cues.")
    for source_cue, output_cue in zip(source_cues, output_cues, strict=True):
        if (
            abs(source_cue[0] - output_cue[0]) > 0.05
            or abs(source_cue[1] - output_cue[1]) > 0.05
            or source_cue[2] != output_cue[2]
        ):
            raise FfmpegExecutionError("Subtitle conversion changed cue timing or text.")


def _av_packet_bounds(
    path: Path, selector: str, ffprobe: str, timeout_seconds: float,
) -> tuple[float, float]:
    try:
        raw = run_bounded_output(
            [ffprobe, "-v", "error", "-select_streams", selector, "-show_packets",
             "-show_entries", "packet=pts_time,duration_time", "-of", "json", str(path)],
            timeout_seconds,
        )
        packets = json.loads(raw).get("packets")
    except (ProbeError, json.JSONDecodeError) as exc:
        raise FfmpegExecutionError("Could not inspect A/V packet timing.") from exc
    if not isinstance(packets, list) or not packets:
        raise FfmpegExecutionError(f"No packet timestamps were observed for stream {selector}.")
    bounds: list[tuple[float, float]] = []
    for packet in packets:
        try:
            start = float(packet["pts_time"])
        except (KeyError, TypeError, ValueError) as exc:
            raise FfmpegExecutionError(f"Stream {selector} has a packet without timing evidence.") from exc
        if "duration_time" not in packet and start < 0:
            # Ignore codec priming packets that precede the first presented sample.
            continue
        try:
            duration = float(packet["duration_time"])
        except (KeyError, TypeError, ValueError) as exc:
            raise FfmpegExecutionError(f"Stream {selector} has a packet without duration evidence.") from exc
        if not math.isfinite(start) or not math.isfinite(duration) or duration <= 0:
            raise FfmpegExecutionError(f"Stream {selector} has invalid packet timing evidence.")
        bounds.append((start, start + duration))
    if not bounds:
        raise FfmpegExecutionError(f"Stream {selector} has no presented packet timing evidence.")
    return min(item[0] for item in bounds), max(item[1] for item in bounds)


def _verify_av_sync_preservation(
    source: Path, output: Path, ffprobe: str, timeout_seconds: float,
    *, tolerance_ms: float = 50,
) -> float:
    source_video = _av_packet_bounds(source, "v:0", ffprobe, timeout_seconds)
    source_audio = _av_packet_bounds(source, "a:0", ffprobe, timeout_seconds)
    output_video = _av_packet_bounds(output, "v:0", ffprobe, timeout_seconds)
    output_audio = _av_packet_bounds(output, "a:0", ffprobe, timeout_seconds)
    source_offsets = (source_audio[0] - source_video[0], source_audio[1] - source_video[1])
    output_offsets = (output_audio[0] - output_video[0], output_audio[1] - output_video[1])
    drift_ms = max(abs(out - original) for out, original in zip(output_offsets, source_offsets, strict=True)) * 1000
    if max(abs(value) for value in output_offsets) * 1000 > tolerance_ms:
        raise FfmpegExecutionError("Burn-in output A/V packet alignment exceeds the fixture tolerance.")
    if drift_ms > tolerance_ms:
        raise FfmpegExecutionError("Burn-in changed the source A/V packet alignment beyond tolerance.")
    return drift_ms


def verify_ffmpeg_subtitle_burn_in_transform(
    source_path: str | Path,
    source_format: Format,
    target: Format,
    *,
    quality_loss: float,
    estimated_latency_ms: float,
    inventory: FfmpegBuildInventory | None = None,
    ffmpeg: str | None = None,
    ffprobe: str | None = None,
    timeout_seconds: float = 30,
) -> VerifiedFfmpegTransform:
    """Verify rendering one selected embedded subtitle track into SDR video.

    Selection is explicit in the input video bundle. The result removes all
    subtitle streams and retains the synchronized audio streams. Pixel-quality
    qualification remains fixture- and receiver-specific.
    """
    if not 0 <= quality_loss <= 1 or not math.isfinite(estimated_latency_ms) or estimated_latency_ms < 0:
        raise ValueError("Quality loss must be in [0,1] and latency estimate must be finite and nonnegative.")
    if timeout_seconds <= 0:
        raise ValueError("Verification timeout must be positive.")
    if (
        source_format.media_type != MediaType.video or source_format.video is None
        or target.media_type != MediaType.video or target.video is None
        or source_format.subtitle_tracks is None
        or source_format.selected_subtitle_stream_index is None
        or target.subtitle_tracks != () or target.selected_subtitle_stream_index is not None
    ):
        raise FfmpegExecutionError("Burn-in requires a video bundle with one selected track and a subtitle-free target.")
    selected = next((
        track for track in source_format.subtitle_tracks
        if track.stream_index == source_format.selected_subtitle_stream_index
    ), None)
    text_codecs = {"subrip", "mov_text", "ass", "ssa", "webvtt"}
    image_codecs = {"dvd_subtitle", "dvb_subtitle", "hdmv_pgs_subtitle", "xsub"}
    if (
        selected is None or selected.stream_index is None
        or selected.kind == "text" and selected.codec not in text_codecs
        or selected.kind == "image" and selected.codec not in image_codecs
        or selected.kind not in {"text", "image"}
        or any(track.stream_index is None for track in source_format.subtitle_tracks)
    ):
        raise FfmpegExecutionError("Burn-in requires an explicitly indexed supported text or image subtitle.")
    source_video, target_video = source_format.video, target.video
    if (
        source_video.hdr is not False or target_video.hdr is not False
        or source_video.width <= 0 or source_video.height <= 0
        or (source_video.width, source_video.height, source_video.framerate)
        != (target_video.width, target_video.height, target_video.framerate)
    ):
        raise FfmpegExecutionError("Burn-in currently requires known SDR video with unchanged geometry and frame rate.")
    source = Path(source_path)
    if not source.is_file():
        raise FfmpegExecutionError("Verification source fixture is unavailable.")
    try:
        build = inventory or discover_ffmpeg_build(ffmpeg, ffprobe)
    except RuntimeError as exc:
        raise FfmpegExecutionError("Could not discover the FFmpeg build for verification.") from exc
    encoder = _required_encoder("subtitle_burn_in", target)
    required_filter = "overlay" if selected.kind == "image" else "subtitles"
    if encoder is None or encoder not in build.encoders or required_filter not in build.filters:
        raise FfmpegExecutionError("Selected FFmpeg build lacks the video encoder or subtitle rendering filter.")
    source_indexes = sorted(track.stream_index for track in source_format.subtitle_tracks)
    subtitle_ordinal = source_indexes.index(source_format.selected_subtitle_stream_index)
    av_sync_drift_ms: float | None = None
    try:
        source_observed = probe_local_file(source, ffprobe=build.ffprobe_path)
        _verify_expected_format(source_format, source_observed)
        _verify_container(source_video.container, source_observed)
        selection = check_required_properties(
            selected,
            {name: getattr(selected, name) for name in ("codec", "kind", "stream_index")},
        )
        if not selection.satisfied:
            raise FfmpegExecutionError("Selected subtitle lacks fresh evidence: " + "; ".join(selection.violations))
        if selected.kind == "text":
            _subtitle_packet_signature(
                source, selected.codec or "", build.ffprobe_path, timeout_seconds,
                subtitle_ordinal=subtitle_ordinal,
            )
        with tempfile.TemporaryDirectory(prefix=".ozma-ffmpeg-burn-verify-") as temp_name:
            suffix = f".{target_video.container or 'mkv'}"
            output = Path(temp_name) / f"verified{suffix}"
            command = _build_command(
                build.ffmpeg_path, source, output, "subtitle_burn_in", target,
                source_format=source_format,
            )
            try:
                subprocess.run(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL, timeout=timeout_seconds,
                    check=True, shell=False,
                )
            except (OSError, subprocess.SubprocessError) as exc:
                raise FfmpegExecutionError("Synthetic FFmpeg subtitle burn-in failed.") from exc
            observed = probe_local_file(output, ffprobe=build.ffprobe_path)
            _verify_expected_format(target, observed)
            _verify_container(target_video.container, observed)
            _verify_preserved_tracks(
                source_observed, observed, audio_is_transformed=False,
                video_is_transformed=True, subtitles_are_burned_in=True,
            )
            if source_observed.audio_tracks:
                av_sync_drift_ms = _verify_av_sync_preservation(
                    source, output, build.ffprobe_path, timeout_seconds,
                )
    except ProbeError as exc:
        raise FfmpegExecutionError("Probe failed during subtitle burn-in verification.") from exc

    capability = TransformCapability(
        id=f"ffmpeg-{encoder}-subtitle-burn-in",
        provider="ffmpeg", revision=build.revision,
        operation="subtitle_burn_in", inputs=(source_format,), outputs=(target,),
        execution_instance_id=build.execution_instance_id,
        evidence=TransformEvidence.verified,
        quality_loss=quality_loss, latency_ms=estimated_latency_ms,
        **_verification_metadata(observed, build.revision, "subtitle_burn_in", quality_loss),
    )
    return VerifiedFfmpegTransform(capability, observed, av_sync_drift_ms)


def _verify_container(expected: str | None, observed: MediaPresentationFormat) -> None:
    if expected is None:
        return
    if property_evidence_freshness(observed, "container") != EvidenceFreshness.fresh:
        raise FfmpegExecutionError("Probed output container lacks fresh evidence.")
    aliases = {"mp4": ("mp4", "mov"), "m4v": ("mp4", "mov"),
               "mkv": ("matroska",), "ts": ("mpegts",)}
    accepted = aliases.get(expected.casefold(), (expected.casefold(),))
    container = str(observed.container).casefold()
    if not any(item in container for item in accepted):
        raise FfmpegExecutionError(f"Probed output container does not match {expected}.")


def _track_signature(presentation: MediaPresentationFormat, *, include_audio_codec: bool) -> tuple[Counter, Counter]:
    def language_key(language: str | None) -> str | None:
        return None if language is None or language.casefold() in {"und", "unknown"} else language

    audio = Counter(
        (
            item.codec if include_audio_codec else None,
            language_key(item.language),
            item.role,
            item.sample_rate if include_audio_codec else None,
            item.channels if include_audio_codec else None,
        )
        for item in presentation.audio_tracks
    )
    subtitles = Counter(
        (item.codec, language_key(item.language), item.role, item.forced, item.hearing_impaired)
        for item in presentation.subtitle_tracks
    )
    return audio, subtitles


def _verify_preserved_tracks(
    source: MediaPresentationFormat,
    output: MediaPresentationFormat,
    *,
    audio_is_transformed: bool,
    video_is_transformed: bool = False,
    subtitles_are_burned_in: bool = False,
) -> None:
    source_signature = _track_signature(source, include_audio_codec=not audio_is_transformed)
    output_signature = _track_signature(output, include_audio_codec=not audio_is_transformed)
    tracks_match = (
        source_signature[0] == output_signature[0]
        and not output.subtitle_tracks
        if subtitles_are_burned_in
        else source_signature == output_signature
    )
    if not tracks_match:
        raise FfmpegExecutionError("Output lost or changed an audio or subtitle track contract.")
    if not video_is_transformed and source.video is not None:
        if output.video is None or _video_signature(source.video) != _video_signature(output.video):
            raise FfmpegExecutionError("Output lost or changed the preserved video stream.")


def _video_signature(video: VideoFormat) -> tuple[Any, ...]:
    return (
        video.codec, video.width, video.height, round(video.framerate, 3),
        video.bit_depth, video.pixel_format, video.chroma_subsampling,
        video.color_primaries, video.transfer_characteristics,
        video.matrix_coefficients, video.color_range, video.hdr,
        video.hdr_format, video.dolby_vision_profile,
    )


def _build_command(
    ffmpeg: str,
    source: Path,
    destination: Path,
    operation: str,
    target: Format,
    source_format: Format | None = None,
    video_encoder: str | None = None,
    gpu_index: int | None = None,
) -> list[str]:
    if operation not in {
        "remux", "video_encode", "video_color_convert", "video_tone_map", "subtitle_burn_in",
        "audio_encode", "subtitle_convert",
    }:
        raise FfmpegExecutionError(f"FFmpeg operation is not supported by this executor: {operation}")
    command = [ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i", str(source)]
    if operation == "subtitle_convert":
        if target.subtitle is None:
            raise FfmpegExecutionError("Subtitle conversion requires a concrete subtitle target format.")
        encoder = _SUBTITLE_ENCODERS.get(target.subtitle.codec.casefold())
        if encoder is None:
            raise FfmpegExecutionError("No qualified FFmpeg subtitle encoder mapping exists for the target codec.")
        command += ["-map", "0:s:0", "-c:s", encoder]
    elif operation == "subtitle_burn_in":
        if (
            target.media_type != MediaType.video or target.video is None
            or source_format is None or source_format.media_type != MediaType.video
            or source_format.video is None or source_format.subtitle_tracks is None
            or source_format.selected_subtitle_stream_index is None
        ):
            raise FfmpegExecutionError("Subtitle burn-in requires explicitly observed and selected embedded subtitles.")
        subtitle = next((
            track for track in source_format.subtitle_tracks
            if track.stream_index == source_format.selected_subtitle_stream_index
        ), None)
        if subtitle is None or any(track.stream_index is None for track in source_format.subtitle_tracks):
            raise FfmpegExecutionError("Subtitle burn-in requires unambiguous indexes for all embedded subtitle tracks.")
        text_codecs = {"subrip", "mov_text", "ass", "ssa", "webvtt"}
        image_codecs = {"dvd_subtitle", "dvb_subtitle", "hdmv_pgs_subtitle", "xsub"}
        supported = (
            subtitle.kind == "text" and subtitle.codec in text_codecs
            or subtitle.kind == "image" and subtitle.codec in image_codecs
        )
        if not supported:
            raise FfmpegExecutionError("FFmpeg subtitle burn-in requires a supported text or image track.")
        if subtitle.stream_index is None:
            raise FfmpegExecutionError("Subtitle burn-in requires a probed subtitle stream index.")
        if subtitle.kind == "image":
            command += ["-map", "0:a?", "-c:a", "copy"]
        else:
            command += ["-map", "0:v:0", "-map", "0:a?", "-c:a", "copy"]
    else:
        command += ["-map", "0"]
    if operation == "remux":
        command += ["-c", "copy"]
    elif operation in {"video_encode", "video_color_convert", "video_tone_map", "subtitle_burn_in"}:
        if target.video is None or target.video.codec.casefold() not in _VIDEO_ENCODERS:
            raise FfmpegExecutionError("No qualified FFmpeg video encoder mapping exists for the target codec.")
        selected_encoder = video_encoder or _VIDEO_ENCODERS[target.video.codec.casefold()]
        if selected_encoder not in {*_VIDEO_ENCODERS.values(), *_NVENC_VIDEO_ENCODERS.values()}:
            raise FfmpegExecutionError("Selected FFmpeg video encoder is not supported by this executor.")
        if selected_encoder in _NVENC_VIDEO_ENCODERS.values():
            expected_encoder = _NVENC_VIDEO_ENCODERS.get(target.video.codec.casefold())
            if (
                expected_encoder != selected_encoder or gpu_index is None
                or isinstance(gpu_index, bool) or not isinstance(gpu_index, int) or gpu_index < 0
            ):
                raise FfmpegExecutionError("NVENC requires a matching target codec and explicit nonnegative GPU index.")
            if target.video.pixel_format not in {None, "yuv420p", "yuv420p10le"}:
                raise FfmpegExecutionError("NVENC profile supports only 8-bit or 10-bit 4:2:0 output formats.")
        elif gpu_index is not None:
            raise FfmpegExecutionError("A GPU index can only be set with an NVENC video encoder.")
        command += ["-c", "copy", "-c:v", selected_encoder]
        if selected_encoder in _NVENC_VIDEO_ENCODERS.values():
            command += ["-gpu", str(gpu_index)]
        if operation == "subtitle_burn_in":
            assert source_format is not None and source_format.subtitle_tracks is not None
            assert source_format.selected_subtitle_stream_index is not None
            subtitle_indexes = sorted(track.stream_index for track in source_format.subtitle_tracks)
            subtitle_ordinal = subtitle_indexes.index(source_format.selected_subtitle_stream_index)
            if subtitle.kind == "image":
                command += [
                    "-filter_complex",
                    f"[0:v:0][0:{source_format.selected_subtitle_stream_index}]overlay[v]",
                    "-map", "[v]",
                ]
            else:
                escaped_path = str(source.resolve()).replace("\\", "\\\\").replace(":", "\\:").replace("'", "\\'")
                subtitle_filter = f"subtitles=filename='{escaped_path}':si={subtitle_ordinal}"
                command += ["-vf", subtitle_filter]
        elif operation == "video_color_convert":
            color_filter = _colorspace_filter(target.video)
            command += [
                "-vf", color_filter,
                "-color_primaries", _COLOR_PRIMARIES[target.video.color_primaries or ""],
                "-color_trc", _COLOR_TRANSFERS[target.video.transfer_characteristics or ""],
                "-colorspace", _COLOR_MATRICES[target.video.matrix_coefficients or ""],
                "-color_range", _COLOR_RANGES[target.video.color_range or ""],
            ]
        elif operation == "video_tone_map":
            command += ["-vf", _hdr10_tone_map_filter(target.video)]
            command += [
                "-color_primaries", "bt709", "-color_trc", "bt709",
                "-colorspace", "bt709", "-color_range", "tv",
            ]
        elif operation == "video_encode":
            video_filters: list[str] = []
            if not math.isfinite(target.video.framerate) or target.video.framerate <= 0:
                raise FfmpegExecutionError("Video encode requires a finite, positive target frame rate.")
            if (
                source_format is not None and source_format.video is not None
                and not math.isclose(
                    source_format.video.framerate, target.video.framerate,
                    rel_tol=0.0, abs_tol=1e-9,
                )
            ):
                rate = Fraction(str(target.video.framerate)).limit_denominator(1_000_000)
                rate_text = str(rate.numerator) if rate.denominator == 1 else f"{rate.numerator}/{rate.denominator}"
                video_filters.append(f"fps={rate_text}")
            if target.video.width > 0 and target.video.height > 0 and (
                source_format is None or source_format.video is None
                or (source_format.video.width, source_format.video.height)
                != (target.video.width, target.video.height)
            ):
                video_filters.append(f"scale={target.video.width}:{target.video.height}")
            if video_filters:
                command += ["-vf", ",".join(video_filters)]
        elif target.video.width > 0 and target.video.height > 0:
            command += ["-vf", f"scale={target.video.width}:{target.video.height}"]
        if target.video.bitrate_bps:
            command += ["-b:v", str(target.video.bitrate_bps)]
        if target.video.level is not None:
            command += ["-level:v", str(target.video.level)]
        if target.video.pixel_format:
            command += ["-pix_fmt", target.video.pixel_format]
        if target.video.hdr_format == "hdr10":
            try:
                primaries = _COLOR_PRIMARIES[target.video.color_primaries or ""]
                transfer = _COLOR_TRANSFERS[target.video.transfer_characteristics or ""]
                matrix = _COLOR_MATRICES[target.video.matrix_coefficients or ""]
                color_range = _COLOR_RANGES[target.video.color_range or ""]
            except KeyError as exc:
                raise FfmpegExecutionError("HDR10 encoding requires supported explicit color metadata.") from exc
            command += [
                "-color_primaries", primaries, "-color_trc", transfer,
                "-colorspace", matrix, "-color_range", color_range,
                "-x265-params", _x265_hdr10_params(target.video),
            ]
    elif operation == "audio_encode":
        if target.audio is None or target.audio.codec.casefold() not in _AUDIO_ENCODERS:
            raise FfmpegExecutionError("No qualified FFmpeg audio encoder mapping exists for the target codec.")
        encoder = _AUDIO_ENCODERS[target.audio.codec.casefold()]
        if target.audio.codec.casefold() == "pcm":
            if target.audio.bit_depth not in {8, 16, 24, 32}:
                raise FfmpegExecutionError("PCM output bit depth must be 8, 16, 24, or 32.")
            encoder = "pcm_u8" if target.audio.bit_depth == 8 else f"pcm_s{target.audio.bit_depth}le"
        command += ["-c", "copy", "-c:a", encoder]
        if (
            source_format is not None
            and source_format.audio is not None
            and source_format.audio.channels == 2
            and target.audio.channels == 1
        ):
            # FFmpeg's default stereo-to-mono matrix is build/configuration
            # dependent and can add about 3 dB on the verified AAC path. Use
            # the explicit equal-weight stereo downmix for stable level.
            command += ["-af", "pan=mono|c0=0.5*c0+0.5*c1"]
        elif (
            source_format is not None
            and source_format.audio is not None
            and source_format.audio.channels == 4
            and source_format.audio.channel_layout == "4.0"
            and target.audio.channels == 2
            and target.audio.channel_layout == "stereo"
        ):
            # FFmpeg's 4.0 layout is FL/FR/FC/BC. Fold center and the
            # shared back-center channel into both outputs at -3 dB.
            command += [
                "-af",
                "pan=stereo|FL=FL+0.70710678*FC+0.70710678*BC|"
                "FR=FR+0.70710678*FC+0.70710678*BC,"
                "alimiter=limit=0.50:level=0:attack=5:release=50",
            ]
        elif (
            source_format is not None
            and source_format.audio is not None
            and source_format.audio.channels == 6
            and source_format.audio.channel_layout in {"5.1", "5.1(side)"}
            and target.audio.channels == 2
            and target.audio.channel_layout == "stereo"
        ):
            # Use the declared 5.1-to-stereo matrix: center and surrounds
            # contribute at -3 dB to their respective stereo channels; LFE
            # is omitted. Do not infer channel identity from count alone.
            surround = "SL/SR" if source_format.audio.channel_layout == "5.1(side)" else "BL/BR"
            left_surround, right_surround = surround.split("/")
            command += [
                "-af",
                f"pan=stereo|FL=FL+0.70710678*FC+0.70710678*{left_surround}|"
                f"FR=FR+0.70710678*FC+0.70710678*{right_surround},"
                "alimiter=limit=0.50:level=0:attack=5:release=50",
            ]
        elif (
            source_format is not None
            and source_format.audio is not None
            and source_format.audio.channels == 8
            and source_format.audio.channel_layout == "7.1"
            and target.audio.channels == 2
            and target.audio.channel_layout == "stereo"
        ):
            # The 7.1 policy combines its two surround pairs at -6 dB each;
            # center is -3 dB, fronts are unity, and LFE is omitted.
            command += [
                "-af",
                "pan=stereo|FL=FL+0.70710678*FC+0.5*BL+0.5*SL|"
                "FR=FR+0.70710678*FC+0.5*BR+0.5*SR,"
                "alimiter=limit=0.50:level=0:attack=5:release=50",
            ]
        elif (
            source_format is not None
            and source_format.audio is not None
            and source_format.audio.channels > target.audio.channels
        ):
            raise FfmpegExecutionError(
                "No qualified explicit downmix matrix exists for this source layout and target."
            )
        if target.audio.sample_rate > 0:
            command += ["-ar", str(target.audio.sample_rate)]
        if target.audio.channels > 0:
            command += ["-ac", str(target.audio.channels)]
    muxer = _MUXERS.get(destination.suffix.removeprefix(".").casefold())
    if target.media_type == MediaType.video and target.video and target.video.container:
        muxer = _MUXERS.get(target.video.container.casefold(), muxer)
    if target.media_type == MediaType.audio and target.audio and target.audio.container:
        muxer = _MUXERS.get(target.audio.container.casefold(), muxer)
    if muxer is None:
        raise FfmpegExecutionError("Target container is unknown; name the output with a supported extension.")
    return command + ["-f", muxer, str(destination)]


def _required_encoder(operation: str, target: Format) -> str | None:
    if operation in {"video_encode", "video_color_convert", "video_tone_map", "subtitle_burn_in"} and target.video is not None:
        return _VIDEO_ENCODERS.get(target.video.codec.casefold())
    if operation == "audio_encode" and target.audio is not None:
        codec = target.audio.codec.casefold()
        if codec == "pcm":
            if target.audio.bit_depth not in {8, 16, 24, 32}:
                return None
            return "pcm_u8" if target.audio.bit_depth == 8 else f"pcm_s{target.audio.bit_depth}le"
        return _AUDIO_ENCODERS.get(codec)
    if operation == "subtitle_convert" and target.subtitle is not None:
        return _SUBTITLE_ENCODERS.get(target.subtitle.codec.casefold())
    return None


def _ffmpeg_child_environment(video_encoder: str | None) -> dict[str, str] | None:
    """Align CUDA ordinals with PCI bus order for explicitly selected NVENC."""
    if video_encoder not in _NVENC_VIDEO_ENCODERS.values():
        return None
    return nvenc_child_environment(video_encoder)


def _encoder_for_verified_step(step_id: str, operation: str, target: Format) -> tuple[str | None, int | None]:
    """Resolve an explicitly verified encoder choice without changing defaults."""
    default = _required_encoder(operation, target)
    if operation != "video_encode" or not step_id.startswith("ffmpeg-") or not step_id.endswith("-video-encode"):
        return default, None
    selected = step_id[len("ffmpeg-"):-len("-video-encode")]
    gpu_match = re.fullmatch(r"(h264_nvenc|hevc_nvenc)-gpu-(\d+)", selected)
    if gpu_match:
        return gpu_match.group(1), int(gpu_match.group(2))
    if selected in _VIDEO_ENCODERS.values() or selected in _NVENC_VIDEO_ENCODERS.values():
        return selected, None
    return default, None


def verify_ffmpeg_video_transform(
    source_path: str | Path,
    source_format: Format,
    target: Format,
    *,
    quality_loss: float,
    estimated_latency_ms: float,
    inventory: FfmpegBuildInventory | None = None,
    ffmpeg: str | None = None,
    ffprobe: str | None = None,
    timeout_seconds: float = 30,
    video_encoder: str | None = None,
    gpu_index: int | None = None,
) -> VerifiedFfmpegTransform:
    """Verify one video-encode edge against a supplied media fixture.

    The source fixture must match the declared input. Output metadata and track
    continuity are probed. Quality loss and operational latency remain explicit
    caller estimates; passing this check is not visual-quality qualification.
    """
    if not 0 <= quality_loss <= 1 or not math.isfinite(estimated_latency_ms) or estimated_latency_ms < 0:
        raise ValueError("Quality loss must be in [0,1] and latency estimate must be finite and nonnegative.")
    if timeout_seconds <= 0:
        raise ValueError("Verification timeout must be positive.")
    if (source_format.media_type != MediaType.video or source_format.video is None
            or target.media_type != MediaType.video or target.video is None):
        raise FfmpegExecutionError("Video transform verification requires concrete input and output formats.")
    source = Path(source_path)
    if not source.is_file():
        raise FfmpegExecutionError("Verification source fixture is unavailable.")
    video = target.video
    if video.width <= 0 or video.height <= 0 or video.framerate <= 0:
        raise FfmpegExecutionError("Verification target needs positive dimensions and frame rate.")
    try:
        build = inventory or discover_ffmpeg_build(ffmpeg, ffprobe)
    except RuntimeError as exc:
        raise FfmpegExecutionError("Could not discover the FFmpeg build for verification.") from exc
    encoder = video_encoder or _required_encoder("video_encode", target)
    if encoder in _NVENC_VIDEO_ENCODERS.values():
        if (
            target.video is None
            or _NVENC_VIDEO_ENCODERS.get(target.video.codec.casefold()) != encoder
            or gpu_index is None or isinstance(gpu_index, bool)
            or not isinstance(gpu_index, int) or gpu_index < 0
        ):
            raise FfmpegExecutionError("NVENC verification requires its matching codec and explicit GPU index.")
    elif gpu_index is not None:
        raise FfmpegExecutionError("GPU index is only valid for an explicit NVENC verification.")
    if encoder is None or encoder not in build.encoders:
        raise FfmpegExecutionError("Selected FFmpeg build does not list the requested encoder.")
    try:
        source_observed = probe_local_file(source, ffprobe=build.ffprobe_path)
        _verify_expected_format(source_format, source_observed)
        _verify_container(source_format.video.container, source_observed)
        with tempfile.TemporaryDirectory(prefix=".ozma-ffmpeg-verify-") as temp_name:
            suffix = f".{video.container or 'mkv'}"
            output = Path(temp_name) / f"verified{suffix}"
            command = _build_command(
                build.ffmpeg_path, source, output, "video_encode", target,
                source_format=source_format, video_encoder=encoder, gpu_index=gpu_index,
            )
            try:
                subprocess.run(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL, timeout=timeout_seconds,
                    check=True, shell=False,
                    env=_ffmpeg_child_environment(encoder),
                )
            except (OSError, subprocess.SubprocessError) as exc:
                raise FfmpegExecutionError("Synthetic FFmpeg encoder verification failed.") from exc
            observed = probe_local_file(output, ffprobe=build.ffprobe_path)
            _verify_expected_format(target, observed)
            _verify_container(video.container, observed)
            _verify_preserved_tracks(
                source_observed,
                observed,
                audio_is_transformed=False,
                video_is_transformed=True,
            )
    except ProbeError as exc:
        raise FfmpegExecutionError("Output probe failed during encoder verification.") from exc

    capability = TransformCapability(
        id=(f"ffmpeg-{encoder}-gpu-{gpu_index}-video-encode" if gpu_index is not None
            else f"ffmpeg-{encoder}-video-encode"),
        provider="ffmpeg",
        revision=build.revision,
        operation="video_encode",
        inputs=(source_format,),
        outputs=(target,),
        execution_instance_id=build.execution_instance_id,
        evidence=TransformEvidence.verified,
        quality_loss=quality_loss,
        latency_ms=estimated_latency_ms,
        **_verification_metadata(observed, build.revision, "video_encode", quality_loss),
    )
    return VerifiedFfmpegTransform(capability, observed)


def verify_ffmpeg_sdr_color_transform(
    source_path: str | Path,
    source_format: Format,
    target: Format,
    *,
    quality_loss: float,
    estimated_latency_ms: float,
    inventory: FfmpegBuildInventory | None = None,
    ffmpeg: str | None = None,
    ffprobe: str | None = None,
    timeout_seconds: float = 30,
) -> VerifiedFfmpegTransform:
    """Verify a known-SDR color conversion without changing codec or geometry.

    This qualifies only 8-bit yuv420p SDR conversion through FFmpeg's
    ``colorspace`` filter. It does not qualify HDR transforms or perceptual
    color accuracy.
    """
    if not 0 <= quality_loss <= 1 or not math.isfinite(estimated_latency_ms) or estimated_latency_ms < 0:
        raise ValueError("Quality loss must be in [0,1] and latency estimate must be finite and nonnegative.")
    if timeout_seconds <= 0:
        raise ValueError("Verification timeout must be positive.")
    if (
        source_format.media_type != MediaType.video or source_format.video is None
        or target.media_type != MediaType.video or target.video is None
    ):
        raise FfmpegExecutionError("Color transform verification requires concrete video formats.")
    source, output_video = source_format.video, target.video
    if (
        source.codec.casefold() != output_video.codec.casefold()
        or (source.width, source.height, source.framerate, source.bit_depth, source.pixel_format)
        != (output_video.width, output_video.height, output_video.framerate,
            output_video.bit_depth, output_video.pixel_format)
        or source.container != output_video.container
    ):
        raise FfmpegExecutionError("Color conversion must preserve codec, container, geometry, frame rate, and pixel format.")
    if source.hdr is not False or output_video.hdr is not False:
        raise FfmpegExecutionError("Color conversion requires explicit known-SDR source and target formats.")
    _colorspace_filter(source)
    _colorspace_filter(output_video)
    fields = (
        "color_primaries", "transfer_characteristics", "matrix_coefficients",
        "color_range", "hdr", "pixel_format", "bit_depth", "width", "height",
        "framerate", "codec",
    )
    source_check = check_required_properties(source, {name: getattr(source, name) for name in fields})
    target_check = check_required_properties(output_video, {name: getattr(output_video, name) for name in fields})
    if not source_check.satisfied or not target_check.satisfied:
        raise FfmpegExecutionError("Color conversion requires fresh evidence for all source and target properties.")
    if all(getattr(source, name) == getattr(output_video, name) for name in fields[:4]):
        raise FfmpegExecutionError("Color conversion target must change at least one color property.")
    fixture = Path(source_path)
    if not fixture.is_file():
        raise FfmpegExecutionError("Verification source fixture is unavailable.")
    try:
        build = inventory or discover_ffmpeg_build(ffmpeg, ffprobe)
    except RuntimeError as exc:
        raise FfmpegExecutionError("Could not discover the FFmpeg build for verification.") from exc
    encoder = _required_encoder("video_color_convert", target)
    if encoder is None or encoder not in build.encoders or "colorspace" not in build.filters:
        raise FfmpegExecutionError("Selected FFmpeg build lacks the requested encoder or colorspace filter.")
    try:
        observed_source = probe_local_file(fixture, ffprobe=build.ffprobe_path)
        _verify_expected_format(source_format, observed_source)
        with tempfile.TemporaryDirectory(prefix=".ozma-ffmpeg-color-verify-") as temp_name:
            output = Path(temp_name) / f"verified.{output_video.container or 'mkv'}"
            command = _build_command(build.ffmpeg_path, fixture, output, "video_color_convert", target)
            try:
                subprocess.run(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL, timeout=timeout_seconds,
                    check=True, shell=False,
                )
            except (OSError, subprocess.SubprocessError) as exc:
                raise FfmpegExecutionError("Synthetic FFmpeg color conversion failed.") from exc
            observed = probe_local_file(output, ffprobe=build.ffprobe_path)
            _verify_expected_format(target, observed)
            _verify_container(output_video.container, observed)
            _verify_preserved_tracks(
                observed_source, observed, audio_is_transformed=False,
                video_is_transformed=True,
            )
    except ProbeError as exc:
        raise FfmpegExecutionError("Output probe failed during color conversion verification.") from exc

    capability = TransformCapability(
        id=f"ffmpeg-{encoder}-sdr-colorspace",
        provider="ffmpeg", revision=build.revision,
        operation="video_color_convert", inputs=(source_format,), outputs=(target,),
        execution_instance_id=build.execution_instance_id,
        evidence=TransformEvidence.verified,
        quality_loss=quality_loss, latency_ms=estimated_latency_ms,
        **_verification_metadata(observed, build.revision, "video_color_convert", quality_loss),
    )
    return VerifiedFfmpegTransform(capability, observed)


def verify_ffmpeg_hdr10_tone_map_transform(
    source_path: str | Path,
    source_format: Format,
    target: Format,
    *,
    quality_loss: float,
    estimated_latency_ms: float,
    inventory: FfmpegBuildInventory | None = None,
    ffmpeg: str | None = None,
    ffprobe: str | None = None,
    timeout_seconds: float = 30,
) -> VerifiedFfmpegTransform:
    """Verify a narrow HDR10-to-BT.709 Hable tone-map execution edge.

    The fixture check verifies source/target metadata and track continuity. It
    does not establish that the resulting pixels match a reference or look
    correct on a display; the supplied quality-loss bound remains an estimate.
    """
    if (
        not math.isfinite(quality_loss) or not 0 < quality_loss <= 1
        or not math.isfinite(estimated_latency_ms) or estimated_latency_ms < 0
    ):
        raise ValueError("HDR tone mapping requires a positive quality-loss bound and finite nonnegative latency.")
    if timeout_seconds <= 0:
        raise ValueError("Verification timeout must be positive.")
    if (
        source_format.media_type != MediaType.video or source_format.video is None
        or target.media_type != MediaType.video or target.video is None
    ):
        raise FfmpegExecutionError("Tone-map verification requires concrete video formats.")
    source_video, target_video = source_format.video, target.video
    if (
        source_video.codec.casefold() not in {"hevc", "h265"}
        or source_video.hdr is not True or source_video.hdr_format != "hdr10"
        or source_video.bit_depth != 10 or source_video.pixel_format != "yuv420p10le"
        or source_video.color_primaries != "bt2020"
        or source_video.transfer_characteristics != "smpte2084"
        or source_video.matrix_coefficients != "bt2020nc"
        or not isinstance(source_video.mastering_display, dict)
        or not isinstance(source_video.content_light, dict)
    ):
        raise FfmpegExecutionError("Tone mapping currently requires probed HDR10 Main 10 source metadata.")
    if (
        (source_video.width, source_video.height, source_video.framerate)
        != (target_video.width, target_video.height, target_video.framerate)
    ):
        raise FfmpegExecutionError("HDR10 tone-map verification currently preserves source geometry and frame rate.")
    _hdr10_tone_map_filter(target_video)
    source_properties = (
        "codec", "width", "height", "framerate", "bit_depth", "pixel_format",
        "color_primaries", "transfer_characteristics", "matrix_coefficients",
        "hdr", "hdr_format", "mastering_display", "content_light",
    )
    target_properties = (
        "codec", "width", "height", "framerate", "bit_depth", "pixel_format",
        "color_primaries", "transfer_characteristics", "matrix_coefficients", "color_range", "hdr",
    )
    source_check = check_required_properties(
        source_video, {name: getattr(source_video, name) for name in source_properties},
    )
    target_check = check_required_properties(
        target_video, {name: getattr(target_video, name) for name in target_properties},
    )
    if not source_check.satisfied or not target_check.satisfied:
        raise FfmpegExecutionError("Tone mapping requires fresh evidence for all source and target properties.")
    fixture = Path(source_path)
    if not fixture.is_file():
        raise FfmpegExecutionError("Verification source fixture is unavailable.")
    try:
        build = inventory or discover_ffmpeg_build(ffmpeg, ffprobe)
    except RuntimeError as exc:
        raise FfmpegExecutionError("Could not discover the FFmpeg build for verification.") from exc
    encoder = _required_encoder("video_tone_map", target)
    if (
        encoder is None or encoder not in build.encoders
        or not {"zscale", "tonemap", "colorspace"} <= set(build.filters)
    ):
        raise FfmpegExecutionError("Selected FFmpeg build lacks the tone-map encoder or required filters.")
    try:
        observed_source = probe_local_file(fixture, ffprobe=build.ffprobe_path)
        _verify_expected_format(source_format, observed_source)
        with tempfile.TemporaryDirectory(prefix=".ozma-ffmpeg-tonemap-verify-") as temp_name:
            output = Path(temp_name) / f"verified.{target_video.container or 'mkv'}"
            command = _build_command(build.ffmpeg_path, fixture, output, "video_tone_map", target)
            try:
                subprocess.run(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL, timeout=timeout_seconds,
                    check=True, shell=False,
                )
            except (OSError, subprocess.SubprocessError) as exc:
                raise FfmpegExecutionError("Synthetic FFmpeg HDR10 tone-map verification failed.") from exc
            observed = probe_local_file(output, ffprobe=build.ffprobe_path)
            _verify_expected_format(target, observed)
            _verify_container(target_video.container, observed)
            _verify_preserved_tracks(
                observed_source, observed, audio_is_transformed=False,
                video_is_transformed=True,
            )
    except ProbeError as exc:
        raise FfmpegExecutionError("Output probe failed during HDR10 tone-map verification.") from exc

    capability = TransformCapability(
        id=f"ffmpeg-{encoder}-hdr10-hable-tone-map",
        provider="ffmpeg", revision=build.revision, operation="video_tone_map",
        inputs=(source_format,), outputs=(target,), execution_instance_id=build.execution_instance_id,
        evidence=TransformEvidence.verified, quality_loss=quality_loss,
        latency_ms=estimated_latency_ms,
        **_verification_metadata(observed, build.revision, "video_tone_map", quality_loss),
    )
    return VerifiedFfmpegTransform(capability, observed)


def verify_ffmpeg_audio_transform(
    source_path: str | Path,
    source_format: Format,
    target: Format,
    *,
    quality_loss: float,
    estimated_latency_ms: float,
    inventory: FfmpegBuildInventory | None = None,
    ffmpeg: str | None = None,
    ffprobe: str | None = None,
    timeout_seconds: float = 30,
) -> VerifiedFfmpegTransform:
    """Verify one audio-encode edge against a supplied media fixture.

    Output audio metadata, preserved video, and remaining track contracts are
    probed. Quality loss and operational latency remain caller estimates.
    """
    if not 0 <= quality_loss <= 1 or not math.isfinite(estimated_latency_ms) or estimated_latency_ms < 0:
        raise ValueError("Quality loss must be in [0,1] and latency estimate must be finite and nonnegative.")
    if timeout_seconds <= 0:
        raise ValueError("Verification timeout must be positive.")
    if (source_format.media_type != MediaType.audio or source_format.audio is None
            or target.media_type != MediaType.audio or target.audio is None):
        raise FfmpegExecutionError("Audio transform verification requires concrete input and output formats.")
    source = Path(source_path)
    if not source.is_file():
        raise FfmpegExecutionError("Verification source fixture is unavailable.")
    if target.audio.sample_rate <= 0 or target.audio.channels <= 0:
        raise FfmpegExecutionError("Verification target needs a positive sample rate and channel count.")
    try:
        build = inventory or discover_ffmpeg_build(ffmpeg, ffprobe)
    except RuntimeError as exc:
        raise FfmpegExecutionError("Could not discover the FFmpeg build for verification.") from exc
    encoder = _required_encoder("audio_encode", target)
    if encoder is None or encoder not in build.encoders:
        raise FfmpegExecutionError("Selected FFmpeg build does not list the requested audio encoder.")
    try:
        source_observed = probe_local_file(source, ffprobe=build.ffprobe_path)
        _verify_expected_format(source_format, source_observed)
        with tempfile.TemporaryDirectory(prefix=".ozma-ffmpeg-verify-") as temp_name:
            suffix = f".{target.audio.container or 'mkv'}"
            output = Path(temp_name) / f"verified{suffix}"
            command = _build_command(
                build.ffmpeg_path, source, output, "audio_encode", target,
                source_format=source_format,
            )
            try:
                subprocess.run(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL, timeout=timeout_seconds,
                    check=True, shell=False,
                )
            except (OSError, subprocess.SubprocessError) as exc:
                raise FfmpegExecutionError("Synthetic FFmpeg audio encoder verification failed.") from exc
            observed = probe_local_file(output, ffprobe=build.ffprobe_path)
            _verify_expected_format(target, observed)
            _verify_container(target.audio.container, observed)
            _verify_preserved_tracks(
                source_observed, observed, audio_is_transformed=True,
            )
    except ProbeError as exc:
        raise FfmpegExecutionError("Output probe failed during audio encoder verification.") from exc

    capability = TransformCapability(
        id=f"ffmpeg-{encoder}-audio-encode",
        provider="ffmpeg",
        revision=build.revision,
        operation="audio_encode",
        inputs=(source_format,),
        outputs=(target,),
        execution_instance_id=build.execution_instance_id,
        evidence=TransformEvidence.verified,
        quality_loss=quality_loss,
        latency_ms=estimated_latency_ms,
        **_verification_metadata(observed, build.revision, "audio_encode", quality_loss),
    )
    return VerifiedFfmpegTransform(capability, observed)


def verify_ffmpeg_subtitle_transform(
    source_path: str | Path,
    source_format: Format,
    target: Format,
    *,
    quality_loss: float,
    estimated_latency_ms: float,
    inventory: FfmpegBuildInventory | None = None,
    ffmpeg: str | None = None,
    ffprobe: str | None = None,
    timeout_seconds: float = 30,
) -> VerifiedFfmpegTransform:
    """Verify a single text subtitle sidecar conversion between codecs.

    This operation handles one timed-text file. It does not select a subtitle
    from a video container or burn subtitles into video; those require a
    multi-track transform contract.
    """
    if not 0 <= quality_loss <= 1 or not math.isfinite(estimated_latency_ms) or estimated_latency_ms < 0:
        raise ValueError("Quality loss must be in [0,1] and latency estimate must be finite and nonnegative.")
    if timeout_seconds <= 0:
        raise ValueError("Verification timeout must be positive.")
    if (
        source_format.media_type != MediaType.subtitle or source_format.subtitle is None
        or target.media_type != MediaType.subtitle or target.subtitle is None
    ):
        raise FfmpegExecutionError("Subtitle conversion requires concrete input and output subtitle formats.")
    if source_format.subtitle.kind != "text" or target.subtitle.kind not in {None, "text"}:
        raise FfmpegExecutionError("This verifier supports text subtitle formats only.")
    if source_format.subtitle.codec.casefold() == target.subtitle.codec.casefold():
        raise FfmpegExecutionError("Subtitle conversion target must change the subtitle codec.")
    source = Path(source_path)
    if not source.is_file():
        raise FfmpegExecutionError("Verification subtitle fixture is unavailable.")
    try:
        build = inventory or discover_ffmpeg_build(ffmpeg, ffprobe)
    except RuntimeError as exc:
        raise FfmpegExecutionError("Could not discover the FFmpeg build for verification.") from exc
    encoder = _required_encoder("subtitle_convert", target)
    if encoder is None or encoder not in build.encoders:
        raise FfmpegExecutionError("Selected FFmpeg build does not list the requested subtitle encoder.")
    try:
        source_observed = probe_local_file(source, ffprobe=build.ffprobe_path)
        _verify_expected_format(source_format, source_observed)
        with tempfile.TemporaryDirectory(prefix=".ozma-ffmpeg-subtitle-verify-") as temp_name:
            suffix = {"ass": ".ass", "ssa": ".ssa", "webvtt": ".vtt", "vtt": ".vtt"}.get(
                target.subtitle.codec.casefold(), ".srt",
            )
            output = Path(temp_name) / f"verified{suffix}"
            command = _build_command(build.ffmpeg_path, source, output, "subtitle_convert", target)
            try:
                subprocess.run(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL, timeout=timeout_seconds,
                    check=True, shell=False,
                )
            except (OSError, subprocess.SubprocessError) as exc:
                raise FfmpegExecutionError("Synthetic FFmpeg subtitle conversion failed.") from exc
            observed = probe_local_file(output, ffprobe=build.ffprobe_path)
            _verify_expected_format(target, observed)
            _verify_subtitle_cue_preservation(
                source, output, source_format.subtitle.codec,
                target.subtitle.codec, build.ffprobe_path, timeout_seconds,
            )
    except ProbeError as exc:
        raise FfmpegExecutionError("Subtitle probe failed during conversion verification.") from exc

    capability = TransformCapability(
        id=f"ffmpeg-{encoder}-subtitle-convert",
        provider="ffmpeg", revision=build.revision,
        operation="subtitle_convert", inputs=(source_format,), outputs=(target,),
        execution_instance_id=build.execution_instance_id,
        evidence=TransformEvidence.verified,
        quality_loss=quality_loss, latency_ms=estimated_latency_ms,
        **_verification_metadata(observed, build.revision, "subtitle_convert", quality_loss),
    )
    return VerifiedFfmpegTransform(capability, observed)


def verify_ffmpeg_remux_transform(
    source_path: str | Path,
    source_format: Format,
    target: Format,
    *,
    estimated_latency_ms: float,
    inventory: FfmpegBuildInventory | None = None,
    ffmpeg: str | None = None,
    ffprobe: str | None = None,
    timeout_seconds: float = 30,
) -> VerifiedFfmpegTransform:
    """Verify a container-only remux while preserving all stream contracts."""
    if not math.isfinite(estimated_latency_ms) or estimated_latency_ms < 0:
        raise ValueError("Latency estimate must be finite and nonnegative.")
    if timeout_seconds <= 0:
        raise ValueError("Verification timeout must be positive.")
    if source_format.media_type not in {MediaType.video, MediaType.audio}:
        raise FfmpegExecutionError("Remux verification requires a concrete audio or video format.")
    source_component = source_format._sub()
    target_component = target._sub()
    if source_component is None or target_component is None or source_format.media_type != target.media_type:
        raise FfmpegExecutionError("Remux verification requires matching concrete input and output media types.")
    if not source_component.container or not target_component.container:
        raise FfmpegExecutionError("Remux verification requires declared source and target containers.")
    for name in (
        "codec", "width", "height", "framerate", "bit_depth", "lossy",
        "chroma_subsampling", "profile", "level", "pixel_format",
        "color_primaries", "transfer_characteristics", "matrix_coefficients",
        "color_range", "hdr", "hdr_format", "dolby_vision_profile",
        "sample_rate", "channels", "channel_layout", "channel_map",
    ):
        expected = getattr(target_component, name, None)
        actual = getattr(source_component, name, None)
        if expected is None or expected == 0 or expected == []:
            continue
        if name == "framerate" and isinstance(actual, (int, float)):
            if abs(expected - actual) <= 0.05:
                continue
        if expected != actual:
            raise FfmpegExecutionError("A remux may change only the declared container.")
    source = Path(source_path)
    if not source.is_file():
        raise FfmpegExecutionError("Verification source fixture is unavailable.")
    try:
        build = inventory or discover_ffmpeg_build(ffmpeg, ffprobe)
    except RuntimeError as exc:
        raise FfmpegExecutionError("Could not discover the FFmpeg build for verification.") from exc
    try:
        source_observed = probe_local_file(source, ffprobe=build.ffprobe_path)
        _verify_expected_format(source_format, source_observed)
        _verify_container(source_component.container, source_observed)
        with tempfile.TemporaryDirectory(prefix=".ozma-ffmpeg-verify-") as temp_name:
            suffix = f".{target_component.container}"
            output = Path(temp_name) / f"verified{suffix}"
            command = _build_command(build.ffmpeg_path, source, output, "remux", target)
            try:
                subprocess.run(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL, timeout=timeout_seconds,
                    check=True, shell=False,
                )
            except (OSError, subprocess.SubprocessError) as exc:
                raise FfmpegExecutionError("Synthetic FFmpeg remux verification failed.") from exc
            observed = probe_local_file(output, ffprobe=build.ffprobe_path)
            _verify_expected_format(target, observed)
            _verify_container(target_component.container, observed)
            _verify_preserved_tracks(
                source_observed, observed, audio_is_transformed=False,
            )
    except ProbeError as exc:
        raise FfmpegExecutionError("Output probe failed during remux verification.") from exc

    capability = TransformCapability(
        id=f"ffmpeg-{target_component.container}-remux",
        provider="ffmpeg",
        revision=build.revision,
        operation="remux",
        inputs=(source_format,),
        outputs=(target,),
        execution_instance_id=build.execution_instance_id,
        evidence=TransformEvidence.verified,
        quality_loss=0.0,
        latency_ms=estimated_latency_ms,
        **_verification_metadata(observed, build.revision, "remux", 0.0),
    )
    return VerifiedFfmpegTransform(capability, observed)


def execute_ffmpeg_plan(
    plan: TransformPlan,
    source_path: str | Path,
    output_path: str | Path,
    *,
    ffmpeg: str | None = None,
    ffprobe: str | None = None,
    timeout_seconds: float = 3600,
    inventory: FfmpegBuildInventory | None = None,
) -> FfmpegExecutionResult:
    """Execute verified remux/encode steps in staging, probe each output, publish atomically."""
    source = Path(source_path)
    destination = Path(output_path)
    if timeout_seconds <= 0 or not plan.steps:
        raise ValueError("A positive timeout and non-identity transform plan are required.")
    if not source.is_file() or not source.exists():
        raise FfmpegExecutionError("Source media file is unavailable.")
    if destination.exists():
        raise FfmpegExecutionError("Refusing to overwrite an existing output file.")
    if not destination.parent.is_dir():
        raise FfmpegExecutionError("Output directory must already exist.")
    if len(plan.formats) != len(plan.steps) + 1:
        raise FfmpegExecutionError("Transform plan does not include one concrete format per step boundary.")
    for index, step in enumerate(plan.steps):
        if step.provider.casefold() != "ffmpeg" or step.evidence != TransformEvidence.verified:
            raise FfmpegExecutionError("Only verified FFmpeg capabilities can be executed.")
        if not any(same_format(plan.formats[index], candidate) for candidate in step.inputs):
            raise FfmpegExecutionError(f"Transform {step.id} does not accept its planned input format.")
        if not any(same_format(plan.formats[index + 1], candidate) for candidate in step.outputs):
            raise FfmpegExecutionError(f"Transform {step.id} does not produce its planned output format.")

    try:
        build = inventory or discover_ffmpeg_build(ffmpeg, ffprobe)
    except RuntimeError as exc:
        raise FfmpegExecutionError("Could not discover the FFmpeg build for this plan.") from exc
    if ffmpeg is not None and build.ffmpeg_path != (shutil.which(ffmpeg) or ffmpeg):
        raise FfmpegExecutionError("Discovered FFmpeg binary does not match the requested executable.")
    if ffprobe is not None and build.ffprobe_path != (shutil.which(ffprobe) or ffprobe):
        raise FfmpegExecutionError("Discovered ffprobe binary does not match the requested executable.")
    for index, step in enumerate(plan.steps):
        if step.revision != build.revision:
            raise FfmpegExecutionError(
                f"Transform {step.id} was verified for FFmpeg build {step.revision}, "
                f"but the selected build is {build.revision}."
            )
        if step.execution_instance_id != build.execution_instance_id:
            raise FfmpegExecutionError(
                f"Transform {step.id} was verified for execution instance "
                f"{step.execution_instance_id}, but selected instance is "
                f"{build.execution_instance_id}."
            )
        required_encoder, _ = _encoder_for_verified_step(
            step.id, step.operation, plan.formats[index + 1],
        )
        if step.operation in {
            "video_encode", "video_color_convert", "video_tone_map", "audio_encode", "subtitle_convert",
        } and (
            required_encoder is None or required_encoder not in build.encoders
        ):
            raise FfmpegExecutionError("Selected FFmpeg build does not list the required encoder.")
        if step.operation == "video_color_convert" and "colorspace" not in build.filters:
            raise FfmpegExecutionError("Selected FFmpeg build does not list the colorspace filter.")
        if step.operation == "video_tone_map" and not {"zscale", "tonemap", "colorspace"} <= set(build.filters):
            raise FfmpegExecutionError("Selected FFmpeg build does not list the tone-map filters.")
        if step.operation == "subtitle_burn_in" and "subtitles" not in build.filters:
            raise FfmpegExecutionError("Selected FFmpeg build does not list the subtitles filter.")

    try:
        try:
            original = probe_local_file(source, ffprobe=build.ffprobe_path)
        except ProbeError as exc:
            raise FfmpegExecutionError("Source probe failed before transformation.") from exc
        _verify_expected_format(plan.source, original)
        with tempfile.TemporaryDirectory(prefix=".ozma-media-", dir=destination.parent) as staging_name:
            staging = Path(staging_name)
            current = source
            current_observed = original
            final_staged: Path | None = None
            observed: MediaPresentationFormat | None = None
            for index, step in enumerate(plan.steps):
                _verify_expected_format(plan.formats[index], current_observed)
                target_format = plan.formats[index + 1]
                suffix = destination.suffix or ".mkv"
                staged_output = staging / f"step-{index}{suffix}"
                encoder_selection = (
                    _encoder_for_verified_step(step.id, step.operation, target_format)
                    if step.operation == "video_encode" else (None, None)
                )
                command = _build_command(
                    build.ffmpeg_path, current, staged_output, step.operation, target_format,
                    source_format=plan.formats[index],
                    video_encoder=encoder_selection[0],
                    gpu_index=encoder_selection[1],
                )
                try:
                    subprocess.run(
                        command,
                        stdin=subprocess.DEVNULL,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        timeout=timeout_seconds,
                        check=True,
                        shell=False,
                        env=_ffmpeg_child_environment(encoder_selection[0]),
                    )
                except (OSError, subprocess.SubprocessError) as exc:
                    raise FfmpegExecutionError(f"FFmpeg step {step.id} failed.") from exc
                try:
                    observed = probe_local_file(staged_output, ffprobe=build.ffprobe_path)
                except ProbeError as exc:
                    raise FfmpegExecutionError(f"Output probe failed after step {step.id}.") from exc
                _verify_expected_format(target_format, observed)
                if step.operation == "subtitle_convert":
                    source_subtitle = plan.formats[index].subtitle
                    target_subtitle = target_format.subtitle
                    if source_subtitle is None or target_subtitle is None:
                        raise FfmpegExecutionError("Subtitle plan boundary has no typed subtitle format.")
                    _verify_subtitle_cue_preservation(
                        current, staged_output, source_subtitle.codec,
                        target_subtitle.codec, build.ffprobe_path, timeout_seconds,
                    )
                target_container = (
                    target_format.video.container if target_format.video
                    else target_format.audio.container if target_format.audio
                    else None
                )
                _verify_container(target_container, observed)
                if step.operation != "subtitle_convert":
                    _verify_preserved_tracks(
                        current_observed,
                        observed,
                        audio_is_transformed=step.operation == "audio_encode",
                        video_is_transformed=step.operation in {
                            "video_encode", "video_color_convert", "video_tone_map", "subtitle_burn_in",
                        },
                        subtitles_are_burned_in=step.operation == "subtitle_burn_in",
                    )
                current = staged_output
                current_observed = observed
                final_staged = staged_output
            assert final_staged is not None and observed is not None
            try:
                os.link(final_staged, destination)
            except FileExistsError as exc:
                raise FfmpegExecutionError("Output path appeared during processing; refusing to overwrite it.") from exc
            return FfmpegExecutionResult(destination, observed, len(plan.steps), build.revision)
    except FfmpegExecutionError:
        raise
    except OSError as exc:
        raise FfmpegExecutionError("Could not stage or publish transformed media.") from exc
