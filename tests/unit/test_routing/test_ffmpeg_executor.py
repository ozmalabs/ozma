from __future__ import annotations

import shutil
import subprocess

import pytest

from controller.routing.ffmpeg_executor import (
    FfmpegExecutionError,
    execute_ffmpeg_plan,
    verify_ffmpeg_video_transform,
)
from controller.routing.ffmpeg_provider import discover_ffmpeg_build
from controller.routing.formats import Format, VideoFormat
from controller.routing.model import MediaType
from controller.routing.probe import probe_local_file
from controller.routing.transforms import (
    TransformCapability,
    TransformEvidence,
    TransformPlan,
    plan_transforms,
)


def video_format(codec: str, container: str | None = None) -> Format:
    return Format(
        MediaType.video,
        video=VideoFormat(codec=codec, width=64, height=64, framerate=25, bit_depth=8, container=container),
    )


def probed_video_format(path) -> Format:
    observed = probe_local_file(path)
    assert observed.video is not None
    return Format(MediaType.video, video=observed.video)


def test_executor_refuses_to_overwrite_existing_target(tmp_path):
    source = tmp_path / "source.mp4"
    source.write_bytes(b"source")
    output = tmp_path / "target.mp4"
    output.write_bytes(b"keep")
    fmt = video_format("mpeg4", "mp4")
    # Construct a non-identity path; the executor must reject the existing
    # output before it tries to invoke FFmpeg.
    target = video_format("h264", "mp4")
    plan = TransformPlan(
        fmt, target,
        (TransformCapability("encode", "ffmpeg", "test", "video_encode", (fmt,), (target,),
                             evidence=TransformEvidence.verified),),
        (fmt, target), 0.1, 1.0,
    )

    with pytest.raises(FfmpegExecutionError, match="overwrite"):
        execute_ffmpeg_plan(plan, source, output)
    assert output.read_bytes() == b"keep"


def test_executor_rejects_unverified_capability(tmp_path):
    source = tmp_path / "source.mp4"
    source.write_bytes(b"source")
    fmt = video_format("mpeg4", "mp4")
    target = video_format("h264", "mp4")
    capability = TransformCapability(
        "encode", "ffmpeg", "test", "video_encode", (fmt,), (target,),
        evidence=TransformEvidence.discovered,
    )
    plan = TransformPlan(fmt, target, (capability,), (fmt, target), 0.1, 1.0)

    with pytest.raises(FfmpegExecutionError, match="verified"):
        execute_ffmpeg_plan(plan, source, tmp_path / "target.mp4")


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_verified_video_transform_is_staged_probed_and_published(tmp_path):
    source = tmp_path / "source.mp4"
    target = tmp_path / "target.mp4"
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            "color=c=red:s=64x64:r=25", "-frames:v", "1", "-c:v", "mpeg4", "-y", str(source),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    source_format = probed_video_format(source)
    target_format = video_format("mpeg4", "mp4")
    inventory = discover_ffmpeg_build()
    verified = verify_ffmpeg_video_transform(
        source, source_format, target_format, quality_loss=0.0,
        estimated_latency_ms=20.0, inventory=inventory,
    )
    # The executor needs a real transform step even if its input and output
    # representation are identical (e.g. a verified quality optimization).
    plan = TransformPlan(
        source_format, target_format,
        plan_transforms(source_format, target_format, (verified.capability,)).steps,
        (source_format, target_format), 0.0, 20.0,
    )

    result = execute_ffmpeg_plan(plan, source, target, inventory=inventory)

    assert result.verified_steps == 1
    assert result.output_path == target
    assert result.observed.video is not None
    assert result.observed.video.codec == "mpeg4"
    assert result.observed.video.width == 64
    assert result.build_revision == inventory.revision
    assert target.is_file()
    assert not list(tmp_path.glob(".ozma-media-*"))


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_video_transform_preserves_audio_and_subtitle_tracks(tmp_path):
    source = tmp_path / "multitrack.mp4"
    target = tmp_path / "multitrack-out.mp4"
    subtitles = tmp_path / "captions.srt"
    subtitles.write_text("\n".join(("1", "00:00:00,000 --> 00:00:00,800", "hello", "")))
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            "color=c=red:s=64x64:r=25", "-f", "lavfi", "-i",
            "sine=frequency=1000:sample_rate=48000", "-i", str(subtitles),
            "-map", "0:v", "-map", "1:a", "-map", "2:s", "-t", "1",
            "-c:v", "mpeg4", "-c:a", "aac", "-c:s", "mov_text", "-y", str(source),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    media_format = probed_video_format(source)
    target_format = video_format("mpeg4", "mp4")
    inventory = discover_ffmpeg_build()
    verified = verify_ffmpeg_video_transform(
        source, media_format, target_format, quality_loss=0.0,
        estimated_latency_ms=20.0, inventory=inventory,
    )
    target_format = verified.capability.outputs[0]
    planned = plan_transforms(media_format, target_format, (verified.capability,))
    plan = TransformPlan(
        media_format, target_format, planned.steps, planned.formats,
        planned.total_quality_loss, planned.estimated_latency_ms,
    )

    result = execute_ffmpeg_plan(plan, source, target, inventory=inventory)

    assert len(result.observed.audio_tracks) == 1
    assert len(result.observed.subtitle_tracks) == 1
    assert result.observed.subtitle_tracks[0].codec == "mov_text"


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_verifier_rejects_declared_source_that_does_not_match_fixture(tmp_path):
    source = tmp_path / "source.mp4"
    subprocess.run(
        ["ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
         "color=c=red:s=64x64:r=25", "-frames:v", "1", "-c:v", "mpeg4", "-y", str(source)],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    declared_source = video_format("h264", "mp4")
    target = video_format("mpeg4", "mp4")
    inventory = discover_ffmpeg_build()

    with pytest.raises(FfmpegExecutionError, match="video codec"):
        verify_ffmpeg_video_transform(
            source, declared_source, target, quality_loss=0.0,
            estimated_latency_ms=10.0, inventory=inventory,
        )


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_executor_rejects_a_capability_verified_for_another_build(tmp_path):
    source = tmp_path / "source.mp4"
    source.write_bytes(b"fixture")
    source_format = video_format("mpeg4", "mp4")
    target_format = video_format("mpeg4", "mp4")
    capability = TransformCapability(
        "mpeg4-encode", "ffmpeg", "some-other-build", "video_encode",
        (source_format,), (target_format,), evidence=TransformEvidence.verified,
    )
    plan = TransformPlan(
        source_format, target_format, (capability,), (source_format, target_format), 0.0, 1.0,
    )

    with pytest.raises(FfmpegExecutionError, match="selected build"):
        execute_ffmpeg_plan(plan, source, tmp_path / "target.mp4")
