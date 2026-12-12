# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Staged FFmpeg materialization for the initial verified transform set."""

from __future__ import annotations

from dataclasses import dataclass
from collections import Counter
from pathlib import Path
import os
import math
import shutil
import subprocess
import tempfile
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
from .probe import ProbeError, probe_local_file
from .ffmpeg_provider import FfmpegBuildInventory, discover_ffmpeg_build
from .transforms import TransformCapability, TransformEvidence, TransformPlan


class FfmpegExecutionError(RuntimeError):
    """A transform could not be safely materialized and verified."""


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


_VIDEO_ENCODERS = {
    "h264": "libx264",
    "hevc": "libx265",
    "h265": "libx265",
    "av1": "libsvtav1",
    "vp9": "libvpx-vp9",
    "mpeg4": "mpeg4",
    "mjpeg": "mjpeg",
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
_MUXERS = {
    "mp4": "mp4",
    "m4v": "mp4",
    "mov": "mov",
    "mkv": "matroska",
    "matroska": "matroska",
    "webm": "webm",
    "ts": "mpegts",
    "mpegts": "mpegts",
}


def _codec_matches(expected: str, observed: str) -> bool:
    aliases = {"h265": "hevc", "hevc": "hevc", "h264": "h264"}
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
            "hdr_format", "dolby_vision_profile", "chroma_subsampling",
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
    raise FfmpegExecutionError("FFmpeg executor supports only concrete video or audio formats.")


def _verify_expected_format(expected: Format, observed: MediaPresentationFormat) -> None:
    target, required = _required_fields(expected)
    if expected.media_type == MediaType.video:
        actual = observed.video
        if actual is None or not _codec_matches(target.codec, actual.codec):
            raise FfmpegExecutionError("Probed video codec does not match the declared format.")
    else:
        actual = next(iter(observed.audio_tracks), None)
        if actual is None or not _codec_matches(target.codec, actual.codec):
            raise FfmpegExecutionError("Probed audio codec does not match the declared format.")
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
    audio = Counter(
        (
            item.codec if include_audio_codec else None,
            item.language,
            item.role,
            item.sample_rate if include_audio_codec else None,
            item.channels if include_audio_codec else None,
        )
        for item in presentation.audio_tracks
    )
    subtitles = Counter(
        (item.codec, item.language, item.role, item.forced, item.hearing_impaired)
        for item in presentation.subtitle_tracks
    )
    return audio, subtitles


def _verify_preserved_tracks(
    source: MediaPresentationFormat,
    output: MediaPresentationFormat,
    *,
    audio_is_transformed: bool,
) -> None:
    if _track_signature(source, include_audio_codec=not audio_is_transformed) != _track_signature(
        output, include_audio_codec=not audio_is_transformed,
    ):
        raise FfmpegExecutionError("Output lost or changed an audio or subtitle track contract.")


def _build_command(
    ffmpeg: str,
    source: Path,
    destination: Path,
    operation: str,
    target: Format,
) -> list[str]:
    if operation not in {"remux", "video_encode", "audio_encode"}:
        raise FfmpegExecutionError(f"FFmpeg operation is not supported by this executor: {operation}")
    command = [ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i", str(source), "-map", "0"]
    if operation == "remux":
        command += ["-c", "copy"]
    elif operation == "video_encode":
        if target.video is None or target.video.codec.casefold() not in _VIDEO_ENCODERS:
            raise FfmpegExecutionError("No qualified FFmpeg video encoder mapping exists for the target codec.")
        command += ["-c", "copy", "-c:v", _VIDEO_ENCODERS[target.video.codec.casefold()]]
        if target.video.width > 0 and target.video.height > 0:
            command += ["-vf", f"scale={target.video.width}:{target.video.height}"]
        if target.video.bitrate_bps:
            command += ["-b:v", str(target.video.bitrate_bps)]
        if target.video.pixel_format:
            command += ["-pix_fmt", target.video.pixel_format]
    else:
        if target.audio is None or target.audio.codec.casefold() not in _AUDIO_ENCODERS:
            raise FfmpegExecutionError("No qualified FFmpeg audio encoder mapping exists for the target codec.")
        encoder = _AUDIO_ENCODERS[target.audio.codec.casefold()]
        if target.audio.codec.casefold() == "pcm":
            if target.audio.bit_depth not in {8, 16, 24, 32}:
                raise FfmpegExecutionError("PCM output bit depth must be 8, 16, 24, or 32.")
            encoder = "pcm_u8" if target.audio.bit_depth == 8 else f"pcm_s{target.audio.bit_depth}le"
        command += ["-c", "copy", "-c:a", encoder]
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
    if operation == "video_encode" and target.video is not None:
        return _VIDEO_ENCODERS.get(target.video.codec.casefold())
    if operation == "audio_encode" and target.audio is not None:
        codec = target.audio.codec.casefold()
        if codec == "pcm":
            if target.audio.bit_depth not in {8, 16, 24, 32}:
                return None
            return "pcm_u8" if target.audio.bit_depth == 8 else f"pcm_s{target.audio.bit_depth}le"
        return _AUDIO_ENCODERS.get(codec)
    return None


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
    encoder = _required_encoder("video_encode", target)
    if encoder is None or encoder not in build.encoders:
        raise FfmpegExecutionError("Selected FFmpeg build does not list the requested encoder.")
    try:
        source_observed = probe_local_file(source, ffprobe=build.ffprobe_path)
        _verify_expected_format(source_format, source_observed)
        _verify_container(source_format.video.container, source_observed)
        with tempfile.TemporaryDirectory(prefix=".ozma-ffmpeg-verify-") as temp_name:
            suffix = f".{video.container or 'mkv'}"
            output = Path(temp_name) / f"verified{suffix}"
            command = _build_command(build.ffmpeg_path, source, output, "video_encode", target)
            try:
                subprocess.run(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL, timeout=timeout_seconds,
                    check=True, shell=False,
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
            )
    except ProbeError as exc:
        raise FfmpegExecutionError("Output probe failed during encoder verification.") from exc

    capability = TransformCapability(
        id=f"ffmpeg-{encoder}-video-encode",
        provider="ffmpeg",
        revision=build.revision,
        operation="video_encode",
        inputs=(source_format,),
        outputs=(target,),
        evidence=TransformEvidence.verified,
        quality_loss=quality_loss,
        latency_ms=estimated_latency_ms,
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
    for step in plan.steps:
        if step.provider.casefold() != "ffmpeg" or step.evidence != TransformEvidence.verified:
            raise FfmpegExecutionError("Only verified FFmpeg capabilities can be executed.")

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
        required_encoder = _required_encoder(step.operation, plan.formats[index + 1])
        if step.operation in {"video_encode", "audio_encode"} and (
            required_encoder is None or required_encoder not in build.encoders
        ):
            raise FfmpegExecutionError("Selected FFmpeg build does not list the required encoder.")

    try:
        try:
            original = probe_local_file(source, ffprobe=build.ffprobe_path)
        except ProbeError as exc:
            raise FfmpegExecutionError("Source probe failed before transformation.") from exc
        _verify_expected_format(plan.source, original)
        with tempfile.TemporaryDirectory(prefix=".ozma-media-", dir=destination.parent) as staging_name:
            staging = Path(staging_name)
            current = source
            final_staged: Path | None = None
            observed: MediaPresentationFormat | None = None
            for index, step in enumerate(plan.steps):
                target_format = plan.formats[index + 1]
                suffix = destination.suffix or ".mkv"
                staged_output = staging / f"step-{index}{suffix}"
                command = _build_command(
                    build.ffmpeg_path, current, staged_output, step.operation, target_format,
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
                    )
                except (OSError, subprocess.SubprocessError) as exc:
                    raise FfmpegExecutionError(f"FFmpeg step {step.id} failed.") from exc
                try:
                    observed = probe_local_file(staged_output, ffprobe=build.ffprobe_path)
                except ProbeError as exc:
                    raise FfmpegExecutionError(f"Output probe failed after step {step.id}.") from exc
                _verify_expected_format(target_format, observed)
                target_container = (
                    target_format.video.container if target_format.video
                    else target_format.audio.container if target_format.audio
                    else None
                )
                _verify_container(target_container, observed)
                _verify_preserved_tracks(
                    original,
                    observed,
                    audio_is_transformed=step.operation == "audio_encode",
                )
                current = staged_output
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
