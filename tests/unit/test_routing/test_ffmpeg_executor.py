from __future__ import annotations

import shutil
import subprocess
import struct
from array import array
import math
from dataclasses import replace
from datetime import datetime, timezone
import os
from pathlib import Path

import pytest

from controller.routing.ffmpeg_executor import (
    FfmpegExecutionError,
    _build_command,
    _ffmpeg_child_environment,
    _encoder_for_verified_step,
    execute_ffmpeg_plan,
    verify_ffmpeg_audio_transform,
    verify_ffmpeg_hdr10_tone_map_transform,
    verify_ffmpeg_remux_transform,
    verify_ffmpeg_sdr_color_transform,
    verify_ffmpeg_subtitle_burn_in_transform,
    verify_ffmpeg_subtitle_transform,
    verify_ffmpeg_video_transform,
)
from controller.routing.ffmpeg_provider import discover_ffmpeg_build
from controller.routing.formats import (
    AudioFormat, EvidenceBasis, Format, FormatRange, FormatSet,
    PropertyEvidence, SubtitleFormat, VideoFormat,
)
from controller.routing.graph import RoutingGraph
from controller.routing.intent import Constraints, Intent, StreamIntent
from controller.routing.model import (
    BandwidthSpec, Device, DeviceType, LatencySpec, Link, LinkState, LinkStatus,
    MediaType, Port, PortDirection, PortRef, PortState,
)
from controller.routing.router import Router
from controller.routing.probe import probe_local_file
from controller.routing.transforms import (
    TransformCapability,
    TransformEvidence,
    TransformPlan,
    plan_transforms,
)


def test_explicit_nvenc_child_uses_pci_bus_order_without_changing_parent_env(monkeypatch):
    monkeypatch.setenv("CUDA_DEVICE_ORDER", "FASTEST_FIRST")
    child_environment = _ffmpeg_child_environment("h264_nvenc")
    assert child_environment is not None
    assert child_environment["CUDA_DEVICE_ORDER"] == "PCI_BUS_ID"
    assert _ffmpeg_child_environment("libx264") is None
    assert os.environ["CUDA_DEVICE_ORDER"] == "FASTEST_FIRST"


def video_format(codec: str, container: str | None = None) -> Format:
    return Format(
        MediaType.video,
        video=VideoFormat(codec=codec, width=64, height=64, framerate=25, bit_depth=8, container=container),
    )


def probed_video_format(path) -> Format:
    observed = probe_local_file(path)
    assert observed.video is not None
    return Format(MediaType.video, video=observed.video)


def probed_audio_format(path) -> Format:
    observed = probe_local_file(path)
    assert observed.audio_tracks
    return Format(MediaType.audio, audio=observed.audio_tracks[0])


def _pq_signal(luminance_nits: int) -> float:
    m1, m2 = 2610 / 16384, 2523 / 32
    c1, c2, c3 = 3424 / 4096, 2413 / 128, 2392 / 128
    normalized = (luminance_nits / 10_000) ** m1
    return ((c1 + c2 * normalized) / (1 + c3 * normalized)) ** m2


def _pq_limited_yuv10(red_nits: int, green_nits: int, blue_nits: int) -> tuple[int, int, int]:
    red, green, blue = (_pq_signal(value) for value in (red_nits, green_nits, blue_nits))
    kr, kg, kb = 0.2627, 0.6780, 0.0593
    luma = kr * red + kg * green + kb * blue
    cb = (blue - luma) / (2 * (1 - kb))
    cr = (red - luma) / (2 * (1 - kr))
    return round(64 + 876 * luma), round(512 + 896 * cb), round(512 + 896 * cr)


def _hable_bt709_reference(luminance_nits: int) -> float:
    def hable(value: float) -> float:
        a, b, c, d, e, f = 0.15, 0.50, 0.10, 0.20, 0.02, 0.30
        return (value * (value * a + b * c) + d * e) / (value * (value * a + b) + d * f) - e / f

    linear = hable(luminance_nits / 100) / hable(10)
    bt709 = 4.5 * linear if linear < 0.018 else 1.099 * linear**0.45 - 0.099
    return bt709 * 255


def _hable_bt2020_color_reference(rgb_nits: tuple[int, int, int]) -> tuple[float, float, float]:
    """Per-channel FFmpeg Hable map, BT.2020-to-709 matrix, and 709 OETF."""
    def hable(value: float) -> float:
        a, b, c, d, e, f = 0.15, 0.50, 0.10, 0.20, 0.02, 0.30
        return (value * (value * a + b * c) + d * e) / (value * (value * a + b) + d * f) - e / f

    linear_2020 = tuple(hable(value / 100) / hable(10) for value in rgb_nits)
    matrix_2020_to_709 = (
        (1.660491, -0.587641, -0.072850),
        (-0.124550, 1.132900, -0.008349),
        (-0.018151, -0.100579, 1.118730),
    )
    linear_709 = tuple(
        max(0.0, min(1.0, sum(coefficient * value for coefficient, value in zip(row, linear_2020))))
        for row in matrix_2020_to_709
    )
    return tuple(
        255 * (4.5 * value if value < 0.018 else 1.099 * value**0.45 - 0.099)
        for value in linear_709
    )


def _test_verification_evidence():
    observed_at = "2026-12-12T00:00:00Z"
    return {
        "latency_evidence": PropertyEvidence(EvidenceBasis.measured, "test-latency", observed_at=observed_at),
        "verification_evidence": PropertyEvidence(EvidenceBasis.measured, "test-verification", observed_at=observed_at),
        "verification_scope": "synthetic-executor-test",
        "quality_loss_evidence": PropertyEvidence(EvidenceBasis.measured, "test-quality", observed_at=observed_at),
    }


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
                             execution_instance_id="test-instance", evidence=TransformEvidence.verified,
                             **_test_verification_evidence()),),
        (fmt, target), 0.1, 1.0,
    )

    with pytest.raises(FfmpegExecutionError, match="overwrite"):
        execute_ffmpeg_plan(plan, source, output)
    assert output.read_bytes() == b"keep"


def test_explicit_nvenc_command_targets_requested_gpu_without_changing_default():
    target = video_format("h264", "mp4")
    default = _build_command("ffmpeg", Path("source.mp4"), Path("out.mp4"), "video_encode", target)
    nvenc = _build_command(
        "ffmpeg", Path("source.mp4"), Path("out.mp4"), "video_encode", target,
        video_encoder="h264_nvenc", gpu_index=0,
    )

    assert default[default.index("-c:v") + 1] == "libx264"
    assert "-gpu" not in default
    assert nvenc[nvenc.index("-c:v") + 1] == "h264_nvenc"
    assert nvenc[nvenc.index("-gpu") + 1] == "0"


def test_nvenc_command_requires_matching_codec_and_explicit_gpu():
    with pytest.raises(FfmpegExecutionError, match="explicit nonnegative GPU index"):
        _build_command(
            "ffmpeg", Path("source.mp4"), Path("out.mp4"), "video_encode",
            video_format("h264", "mp4"), video_encoder="h264_nvenc",
        )


def test_verified_nvenc_step_keeps_encoder_and_gpu_selection():
    target = video_format("h264", "mp4")
    assert _encoder_for_verified_step(
        "ffmpeg-h264_nvenc-gpu-0-video-encode", "video_encode", target,
    ) == ("h264_nvenc", 0)
    assert _encoder_for_verified_step(
        "ffmpeg-libx264-video-encode", "video_encode", target,
    ) == ("libx264", None)
    with pytest.raises(FfmpegExecutionError, match="matching target codec"):
        _build_command(
            "ffmpeg", Path("source.mp4"), Path("out.mp4"), "video_encode",
            video_format("hevc", "mp4"), video_encoder="h264_nvenc", gpu_index=0,
        )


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


def test_executor_rejects_capability_boundary_that_differs_from_plan(tmp_path):
    source_path = tmp_path / "source.mp4"
    source_path.write_bytes(b"fixture")
    source_format = video_format("mpeg4", "mp4")
    wrong_input = video_format("av1", "mp4")
    target = video_format("h264", "mp4")
    capability = TransformCapability(
        "encode", "ffmpeg", "test", "video_encode", (wrong_input,), (target,),
        execution_instance_id="test-instance", evidence=TransformEvidence.verified,
        **_test_verification_evidence(),
    )
    plan = TransformPlan(
        source_format, target, (capability,), (source_format, target), 0.1, 1.0,
    )

    with pytest.raises(FfmpegExecutionError, match="does not accept its planned input"):
        execute_ffmpeg_plan(plan, source_path, tmp_path / "target.mp4")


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
        plan_transforms(
            source_format, target_format, (verified.capability,),
            instance_resource_budgets={inventory.execution_instance_id: {}},
        ).steps,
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
def test_verified_video_encode_converts_frame_rate_scales_and_preserves_audio(tmp_path):
    inventory = discover_ffmpeg_build()
    if not {"mpeg4", "libx264", "aac"} <= set(inventory.encoders):
        pytest.skip("Installed FFmpeg lacks the software video/audio test encoders")
    source = tmp_path / "24fps-source.mp4"
    output = tmp_path / "12fps-output.mp4"
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=24",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-t", "2", "-c:v", "mpeg4", "-c:a", "aac", "-shortest",
            "-y", str(source),
        ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source_presentation = probe_local_file(source, ffprobe=inventory.ffprobe_path)
    assert source_presentation.video is not None
    assert source_presentation.audio_tracks
    source_video = replace(source_presentation.video, container="mp4")
    target_evidence = dict(source_video.evidence)
    target_evidence["framerate"] = PropertyEvidence(
        EvidenceBasis.declared, "fixture-target:12fps",
        observed_at=datetime.now(timezone.utc).isoformat(),
    )
    target_video = replace(
        source_video, codec="h264", profile=None, level=None,
        width=80, height=44, framerate=12.0, container="mp4",
        evidence=target_evidence,
    )
    source_format = Format(MediaType.video, video=source_video)
    target_format = Format(MediaType.video, video=target_video)
    verified = verify_ffmpeg_video_transform(
        source, source_format, target_format, quality_loss=0.1,
        estimated_latency_ms=50.0, inventory=inventory,
    )
    output_formats = FormatSet(formats=[FormatRange(
        media_type=MediaType.video, video_codecs=["h264"],
    )])
    source_port = Port(
        id="out", device_id="source", direction=PortDirection.source,
        media_type=MediaType.video, current_state=PortState(), format_set=output_formats,
    )
    receiver_port = Port(
        id="in", device_id="receiver", direction=PortDirection.sink,
        media_type=MediaType.video, current_state=PortState(), format_set=output_formats,
    )
    source_device = Device("source", "source", DeviceType.node, ports=[source_port])
    receiver_device = Device("receiver", "receiver", DeviceType.display, ports=[receiver_port])
    graph = RoutingGraph()
    graph.add_device(source_device)
    graph.add_device(receiver_device)
    graph.add_link(Link(
        id="local-video", source=PortRef("source", "out"),
        sink=PortRef("receiver", "in"), transport="local",
        state=LinkState(
            status=LinkStatus.active,
            bandwidth=BandwidthSpec(capacity_bps=100_000_000,
                                    available_bps=100_000_000, used_bps=0),
            latency=LatencySpec(min_ms=1, typical_ms=2, max_ms=5),
        ),
    ))
    intent = Intent(name="play transformed video", streams=[StreamIntent(
        media_type=MediaType.video,
        constraints=Constraints(
            max_latency_ms=100, max_conversions=1, max_quality_loss=0.2,
        ),
    )])
    recommendations = Router(
        graph, [verified.capability],
        instance_resource_budgets={inventory.execution_instance_id: dict(verified.capability.resources)},
    ).recommend_media(
        intent, PortRef("source", "out"), PortRef("receiver", "in"),
        {MediaType.video: (source_format, target_format)},
    )
    pipelines = recommendations[0][1]
    assert pipelines
    plan = pipelines[0].transform_plan
    assert plan is not None
    assert [step.id for step in plan.steps] == [verified.capability.id]
    assert plan.total_quality_loss == pytest.approx(0.1)

    result = execute_ffmpeg_plan(plan, source, output, inventory=inventory)

    assert result.observed.video is not None
    assert (result.observed.video.width, result.observed.video.height) == (80, 44)
    assert result.observed.video.framerate == pytest.approx(12.0, abs=0.01)
    assert result.observed.duration_ms is not None
    assert result.observed.duration_ms == pytest.approx(2_000, abs=100)
    assert len(result.observed.audio_tracks) == len(source_presentation.audio_tracks) == 1
    assert result.observed.audio_tracks[0].codec == source_presentation.audio_tracks[0].codec
    counted_frames = subprocess.run(
        [inventory.ffprobe_path, "-v", "error", "-count_frames", "-select_streams", "v:0",
         "-show_entries", "stream=nb_read_frames", "-of", "default=noprint_wrappers=1:nokey=1",
         str(output)],
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    assert int(counted_frames) == 24


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_verified_hdr10_hevc_encode_preserves_color_and_dynamic_range_metadata(tmp_path):
    inventory = discover_ffmpeg_build()
    if "libx265" not in inventory.encoders:
        pytest.skip("Installed FFmpeg has no libx265 encoder")
    source = tmp_path / "hdr10-source.mkv"
    output = tmp_path / "hdr10-output.mp4"
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            "testsrc2=size=128x72:rate=24", "-t", "1", "-vf",
            "format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv",
            "-c:v", "libx265", "-preset", "ultrafast", "-x265-params",
            "pools=1:frame-threads=1:log-level=error:hdr10=1:repeat-headers=1:"
            "master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50):max-cll=1000,400",
            "-color_primaries", "bt2020", "-color_trc", "smpte2084", "-colorspace", "bt2020nc",
            "-color_range", "tv", "-pix_fmt", "yuv420p10le", "-y", str(source),
        ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source_presentation = probe_local_file(source, ffprobe=inventory.ffprobe_path)
    assert source_presentation.video is not None
    assert source_presentation.video.hdr_format == "hdr10"
    source_video = replace(source_presentation.video, container="mkv")
    target_video = replace(source_video, container="mp4")
    source_format = Format(MediaType.video, video=source_video)
    target_format = Format(MediaType.video, video=target_video)

    verified = verify_ffmpeg_video_transform(
        source, source_format, target_format, quality_loss=0.05,
        estimated_latency_ms=100, inventory=inventory,
    )
    plan = TransformPlan(
        source_format, target_format, (verified.capability,), (source_format, target_format),
        verified.capability.quality_loss, verified.capability.latency_ms,
    )
    result = execute_ffmpeg_plan(plan, source, output, inventory=inventory)

    assert result.observed.video is not None
    assert result.observed.video.hdr_format == "hdr10"
    assert result.observed.video.color_primaries == "bt2020"
    assert result.observed.video.transfer_characteristics == "smpte2084"
    assert result.observed.video.mastering_display == source_video.mastering_display
    assert result.observed.video.content_light == source_video.content_light


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_verified_hdr10_tone_map_routes_executes_and_probes_sdr_output(tmp_path):
    inventory = discover_ffmpeg_build()
    if "libx265" not in inventory.encoders or "libx264" not in inventory.encoders:
        pytest.skip("Installed FFmpeg lacks the software HDR10 test encoders")
    if not {"zscale", "tonemap", "colorspace"} <= set(inventory.filters):
        pytest.skip("Installed FFmpeg lacks the HDR10 tone-map filters")
    levels_nits = (1, 10, 50, 100, 203, 400, 1000)
    color_patches_nits = (
        (100, 0, 0), (0, 100, 0), (0, 0, 100),
        (100, 100, 0), (0, 100, 100), (100, 0, 100),
    )
    patch_levels = tuple((nits, nits, nits) for nits in levels_nits) + color_patches_nits
    patch_width, patch_height = 32, 64
    width, height = patch_width * len(patch_levels), patch_height
    patch_codes = [_pq_limited_yuv10(*rgb) for rgb in patch_levels]
    source_y = [
        y_code for _row in range(height)
        for y_code, _cb, _cr in patch_codes
        for _pixel in range(patch_width)
    ]
    chroma_samples = (width // 2) * (height // 2)
    source_u = [
        cb for _row in range(height // 2)
        for _y_code, cb, _cr in patch_codes
        for _pixel in range(patch_width // 2)
    ]
    source_v = [
        cr for _row in range(height // 2)
        for _y_code, _cb, cr in patch_codes
        for _pixel in range(patch_width // 2)
    ]
    source_bytes = struct.pack(
        f"<{len(source_y) + chroma_samples * 2}H",
        *source_y, *source_u, *source_v,
    )
    raw_source = tmp_path / "pq-luminance-ramp.yuv"
    raw_source.write_bytes(source_bytes)
    source = tmp_path / "tone-map-source.mkv"
    output = tmp_path / "tone-map-target.mp4"
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error",
            "-f", "rawvideo", "-pixel_format", "yuv420p10le",
            "-video_size", f"{width}x{height}", "-framerate", "1", "-i", str(raw_source),
            "-frames:v", "1",
            "-vf", "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv",
            "-c:v", "libx265", "-preset", "ultrafast", "-x265-params",
            "pools=1:frame-threads=1:log-level=error:lossless=1:hdr10=1:repeat-headers=1:"
            "master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50):max-cll=1000,400",
            "-color_primaries", "bt2020", "-color_trc", "smpte2084", "-colorspace", "bt2020nc",
            "-color_range", "tv", "-pix_fmt", "yuv420p10le", "-y", str(source),
        ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source_presentation = probe_local_file(source, ffprobe=inventory.ffprobe_path)
    assert source_presentation.video is not None
    source_video = replace(source_presentation.video, container="mkv")
    observed_at = datetime.now(timezone.utc).isoformat()
    target_evidence = dict(source_video.evidence)
    for name in (
        "codec", "bit_depth", "pixel_format", "color_primaries", "transfer_characteristics",
        "matrix_coefficients", "color_range", "hdr",
    ):
        target_evidence[name] = PropertyEvidence(
            EvidenceBasis.declared, "fixture:bt709-tone-map-target", observed_at=observed_at,
        )
    target_video = replace(
        source_video, codec="h264", container="mp4", bit_depth=8, pixel_format="yuv420p",
        profile=None, level=None, color_primaries="bt709", transfer_characteristics="bt709",
        matrix_coefficients="bt709", hdr=False, hdr_format=None,
        mastering_display=None, content_light=None, evidence=target_evidence,
    )
    source_format = Format(MediaType.video, video=source_video)
    target_format = Format(MediaType.video, video=target_video)
    verified = verify_ffmpeg_hdr10_tone_map_transform(
        source, source_format, target_format, quality_loss=0.25,
        estimated_latency_ms=100, inventory=inventory,
    )
    plan = plan_transforms(
        source_format, target_format, (verified.capability,),
        instance_resource_budgets={inventory.execution_instance_id: {}},
        max_quality_loss=0.5,
    )

    assert plan.steps[0].operation == "video_tone_map"
    assert plan.to_dict()["steps"][0]["sdk_profile"]["operation"] == "tone_map"
    result = execute_ffmpeg_plan(plan, source, output, inventory=inventory)

    assert result.observed.video is not None
    assert result.observed.video.codec == "h264"
    assert result.observed.video.hdr is False
    assert result.observed.video.transfer_characteristics == "bt709"
    assert result.observed.video.pixel_format == "yuv420p"
    decoded_rgb = subprocess.run(
        [inventory.ffmpeg_path, "-hide_banner", "-loglevel", "error", "-i", str(output),
         "-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "pipe:1"],
        check=True, capture_output=True,
    ).stdout
    actual_patch_means = []
    actual_patch_rgb = []
    for patch_index in range(len(patch_levels)):
        channels = [[], [], []]
        for row in range(8, height - 8):
            for column in range(patch_index * patch_width + 8, (patch_index + 1) * patch_width - 8):
                offset = (row * width + column) * 3
                for channel in range(3):
                    channels[channel].append(decoded_rgb[offset + channel])
        means = tuple(sum(channel) / len(channel) for channel in channels)
        actual_patch_rgb.append(means)
        actual_patch_means.append(sum(means) / 3)
    expected_patch_means = [_hable_bt709_reference(nits) for nits in levels_nits]
    assert actual_patch_means[:len(levels_nits)] == sorted(actual_patch_means[:len(levels_nits)])
    assert actual_patch_means[:len(levels_nits)] == pytest.approx(expected_patch_means, abs=6.0)
    primary_rgb = actual_patch_rgb[len(levels_nits):len(levels_nits) + 3]
    assert primary_rgb[0][0] >= 145 and primary_rgb[0][1] <= 10 and primary_rgb[0][2] <= 10
    assert primary_rgb[1][1] >= 140 and primary_rgb[1][0] <= 10 and primary_rgb[1][2] <= 10
    assert primary_rgb[2][2] >= 140 and primary_rgb[2][0] <= 10 and primary_rgb[2][1] <= 10
    secondary_rgb = actual_patch_rgb[-3:]
    assert secondary_rgb[0][0] >= 130 and secondary_rgb[0][1] >= 120 and secondary_rgb[0][2] <= 10
    assert secondary_rgb[1][1] >= 130 and secondary_rgb[1][2] >= 120 and secondary_rgb[1][0] <= 10
    assert secondary_rgb[2][0] >= 160 and secondary_rgb[2][2] >= 130 and secondary_rgb[2][1] <= 10
    expected_color_rgb = [_hable_bt2020_color_reference(rgb) for rgb in color_patches_nits]
    for patch_index, (actual, expected) in enumerate(
        zip(actual_patch_rgb[len(levels_nits):], expected_color_rgb)
    ):
        assert actual == pytest.approx(expected, abs=5.0), (
            f"color patch {patch_index}: measured {actual!r}, expected {expected!r}"
        )



@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_routed_verified_ffmpeg_plan_executes_and_probes_the_selected_output(tmp_path):
    source_path = tmp_path / "source.mp4"
    output_path = tmp_path / "routed-output.mp4"
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            "color=c=blue:s=64x64:r=25", "-frames:v", "2", "-c:v", "mpeg4", "-y",
            str(source_path),
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source_format = probed_video_format(source_path)
    target_format = video_format("h264", "mp4")
    target_format.video.bitrate_bps = 5_000_000
    inventory = discover_ffmpeg_build()
    verified = verify_ffmpeg_video_transform(
        source_path, source_format, target_format,
        quality_loss=0.1, estimated_latency_ms=20.0, inventory=inventory,
    )

    def device(device_id, name, direction):
        return Device(
            id=device_id, name=name, type=DeviceType.node if direction == PortDirection.source else DeviceType.display,
            ports=[Port(
                id="video", device_id=device_id, direction=direction, media_type=MediaType.video,
                current_state=PortState(),
                format_set=FormatSet(formats=[FormatRange(
                    media_type=MediaType.video, video_codecs=["h264"],
                )]),
            )],
        )

    graph = RoutingGraph()
    graph.add_device(device("encoder-host", "Encoder host", PortDirection.source))
    graph.add_device(device("receiver", "Receiver", PortDirection.sink))
    graph.add_link(Link(
        id="media-link", source=PortRef("encoder-host", "video"),
        sink=PortRef("receiver", "video"), transport="test-ip",
        state=LinkState(
            status=LinkStatus.active,
            bandwidth=BandwidthSpec(capacity_bps=20_000_000, available_bps=20_000_000, used_bps=0),
            latency=LatencySpec(min_ms=4, typical_ms=5, max_ms=6),
        ),
    ))
    intent = Intent(name="route and play", streams=[StreamIntent(
        media_type=MediaType.video,
        constraints=Constraints(max_latency_ms=100, max_conversions=1, max_quality_loss=0.2),
    )])

    planned = Router(
        graph, [verified.capability],
        instance_resource_budgets={inventory.execution_instance_id: {}},
    ).recommend_media(
        intent,
        PortRef("encoder-host", "video"),
        PortRef("receiver", "video"),
        {MediaType.video: (source_format, target_format)},
    )
    pipeline = planned[0][1][0]
    assert pipeline.transform_plan.steps[0].id == verified.capability.id
    assert pipeline.to_dict()["transform_plan"]["steps"][0]["id"] == verified.capability.id

    result = execute_ffmpeg_plan(
        pipeline.transform_plan, source_path, output_path, inventory=inventory,
    )

    assert result.verified_steps == pipeline.aggregate.total_conversions == 1
    assert result.observed.video is not None and result.observed.video.codec == "h264"
    assert result.output_path == output_path and output_path.is_file()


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
    planned = plan_transforms(
        media_format, target_format, (verified.capability,),
        instance_resource_budgets={inventory.execution_instance_id: {}},
    )
    plan = TransformPlan(
        media_format, target_format, planned.steps, planned.formats,
        planned.total_quality_loss, planned.estimated_latency_ms,
    )

    result = execute_ffmpeg_plan(plan, source, target, inventory=inventory)

    assert len(result.observed.audio_tracks) == 1
    assert len(result.observed.subtitle_tracks) == 1
    assert result.observed.subtitle_tracks[0].codec == "mov_text"


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_verified_subtitle_conversion_routes_executes_and_probes_output(tmp_path):
    source = tmp_path / "captions.srt"
    output = tmp_path / "captions.ass"
    source.write_text(
        "1\n00:00:00,000 --> 00:00:00,800\nhello\n\n"
        "2\n00:00:01,200 --> 00:00:02,000\nSecond line\n\n"
    )
    observed = probe_local_file(source)
    assert observed.subtitle_tracks and observed.subtitle_tracks[0].codec == "subrip"
    source_format = Format(MediaType.subtitle, subtitle=observed.subtitle_tracks[0])
    target_format = Format(
        MediaType.subtitle,
        subtitle=SubtitleFormat(codec="ass", kind="text"),
    )
    inventory = discover_ffmpeg_build()
    verified = verify_ffmpeg_subtitle_transform(
        source, source_format, target_format, quality_loss=0.01,
        estimated_latency_ms=5.0, inventory=inventory,
    )
    plan = plan_transforms(
        source_format, verified.capability.outputs[0], (verified.capability,),
        instance_resource_budgets={inventory.execution_instance_id: {}},
    )

    result = execute_ffmpeg_plan(plan, source, output, inventory=inventory)

    assert result.verified_steps == 1
    assert result.observed.subtitle_tracks[0].codec == "ass"
    assert output.is_file()
    converted = output.read_text()
    assert "Dialogue: 0,0:00:00.00,0:00:00.80" in converted
    assert "Dialogue: 0,0:00:01.20,0:00:02.00" in converted
    assert "hello" in converted and "Second line" in converted


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_selected_embedded_text_subtitle_is_burned_into_video(tmp_path):
    source = tmp_path / "embedded.mkv"
    output = tmp_path / "burned.mp4"
    first_subtitle = tmp_path / "first.srt"
    selected_subtitle = tmp_path / "selected.srt"
    first_subtitle.write_text("1\n00:00:00,200 --> 00:00:01,000\nFIRST TRACK\n\n")
    selected_subtitle.write_text("1\n00:00:00,200 --> 00:00:01,000\nSELECTED TRACK\n\n")
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
            "-f", "lavfi", "-i", "color=c=black:s=320x180:r=25:d=2",
            "-i", str(first_subtitle), "-i", str(selected_subtitle),
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2",
            "-map", "0:v:0", "-map", "1:s:0", "-map", "2:s:0", "-map", "3:a:0",
            "-vf", "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv",
            "-c:v", "mpeg4", "-c:a", "aac", "-c:s", "srt", "-color_primaries", "bt709",
            "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv",
            str(source),
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    observed = probe_local_file(source)
    assert observed.video is not None and len(observed.subtitle_tracks) == 2
    selected_index = observed.subtitle_tracks[1].stream_index
    source_format = Format(
        MediaType.video,
        video=observed.video,
        subtitle_tracks=tuple(observed.subtitle_tracks),
        selected_subtitle_stream_index=selected_index,
    )
    target_format = Format(
        MediaType.video,
        video=VideoFormat(
            codec="h264", container="mp4", width=320, height=180,
            framerate=25, bit_depth=8, pixel_format="yuv420p", hdr=False,
        ),
        subtitle_tracks=(),
    )
    inventory = discover_ffmpeg_build()
    verified = verify_ffmpeg_subtitle_burn_in_transform(
        source, source_format, target_format, quality_loss=0.12,
        estimated_latency_ms=30, inventory=inventory,
    )
    assert verified.av_sync_drift_ms is not None
    assert verified.av_sync_drift_ms <= 50
    plan = plan_transforms(
        source_format, verified.capability.outputs[0], (verified.capability,),
        instance_resource_budgets={inventory.execution_instance_id: {}},
    )

    result = execute_ffmpeg_plan(plan, source, output, inventory=inventory)

    assert result.observed.video is not None and result.observed.video.codec == "h264"
    assert result.observed.subtitle_tracks == []
    assert len(result.observed.audio_tracks) == 1

    def decoded_gray_frame(path):
        return subprocess.run(
            [
                "ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin",
                "-ss", "0.5", "-i", str(path), "-frames:v", "1",
                "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1",
            ],
            check=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        ).stdout

    selected_frame = decoded_gray_frame(output)
    assert len(selected_frame) == 320 * 180
    assert max(selected_frame) > 180 and sum(value > 80 for value in selected_frame) > 30

    first_source_format = replace(
        source_format,
        selected_subtitle_stream_index=observed.subtitle_tracks[0].stream_index,
    )
    first_verified = verify_ffmpeg_subtitle_burn_in_transform(
        source, first_source_format, target_format, quality_loss=0.12,
        estimated_latency_ms=30, inventory=inventory,
    )
    first_plan = plan_transforms(
        first_source_format, target_format, (first_verified.capability,),
        instance_resource_budgets={inventory.execution_instance_id: {}},
    )
    first_output = tmp_path / "first-track-burned.mp4"
    execute_ffmpeg_plan(first_plan, source, first_output, inventory=inventory)
    assert selected_frame != decoded_gray_frame(first_output)


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_verified_audio_transform_routes_executes_and_preserves_video(tmp_path):
    source = tmp_path / "audio-source.mp4"
    output = tmp_path / "audio-target.mp4"
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            "color=c=green:s=64x64:r=25", "-f", "lavfi", "-i",
            "aevalsrc=0.2*sin(2*PI*440*t)|0.2*sin(2*PI*880*t):s=48000:d=1",
            "-t", "1", "-c:v", "mpeg4",
            "-c:a", "aac", "-y", str(source),
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source_audio = probed_audio_format(source)
    assert source_audio.audio is not None and source_audio.audio.channels == 2
    target_audio = Format(MediaType.audio, audio=AudioFormat(
        codec="aac", container="mp4", sample_rate=44100, channels=1,
    ))
    inventory = discover_ffmpeg_build()
    verified = verify_ffmpeg_audio_transform(
        source, source_audio, target_audio, quality_loss=0.05,
        estimated_latency_ms=10.0, inventory=inventory,
    )
    planned = plan_transforms(
        source_audio, target_audio, (verified.capability,),
        instance_resource_budgets={inventory.execution_instance_id: {}},
    )

    result = execute_ffmpeg_plan(planned, source, output, inventory=inventory)

    assert result.verified_steps == 1
    assert len(result.observed.audio_tracks) == 1
    assert result.observed.audio_tracks[0].codec == "aac"
    assert result.observed.audio_tracks[0].sample_rate == 44100
    assert result.observed.audio_tracks[0].channels == 1
    assert result.observed.video is not None and result.observed.video.codec == "mpeg4"

    def decoded_signal_metrics(path):
        raw = subprocess.run(
            [
                "ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin", "-i", str(path),
                "-map", "0:a:0", "-ac", "1", "-ar", "44100", "-f", "s16le", "pipe:1",
            ],
            check=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        ).stdout
        samples = array("h")
        samples.frombytes(raw[:len(raw) - len(raw) % 2])
        assert samples
        trim = len(samples) // 10
        steady = samples[trim:-trim]
        def tone_amplitude(frequency_hz):
            omega = 2 * math.pi * frequency_hz / 44100
            real = sum(value * math.cos(omega * index) for index, value in enumerate(steady))
            imag = sum(value * math.sin(omega * index) for index, value in enumerate(steady))
            return 2 * math.hypot(real, imag) / len(steady)

        rms = math.sqrt(sum(sample * sample for sample in steady) / len(steady))
        return {frequency: tone_amplitude(frequency) for frequency in (440, 880)}, rms

    source_tones, source_rms = decoded_signal_metrics(source)
    output_tones, output_rms = decoded_signal_metrics(output)
    assert all(amplitude > 2000 for amplitude in source_tones.values())
    assert all(amplitude > 2000 for amplitude in output_tones.values())
    assert source_rms > 500 and output_rms > 500
    assert all(
        0.95 <= output_tones[frequency] / source_tones[frequency] <= 1.05
        for frequency in source_tones
    )
    assert 0.95 <= output_rms / source_rms <= 1.05


@pytest.mark.parametrize(
    "layout,frequencies,left_matrix,right_matrix,omitted_frequency",
    [
        (
            "4.0", (440, 550, 660, 770),
            {440: 1.0, 660: 0.70710678, 770: 0.70710678},
            {550: 1.0, 660: 0.70710678, 770: 0.70710678},
            None,
        ),
        (
            "5.1", (440, 550, 660, 770, 880, 990),
            {440: 1.0, 660: 0.70710678, 880: 0.70710678},
            {550: 1.0, 660: 0.70710678, 990: 0.70710678},
            770,
        ),
        (
            "5.1(side)", (440, 550, 660, 770, 880, 990),
            {440: 1.0, 660: 0.70710678, 880: 0.70710678},
            {550: 1.0, 660: 0.70710678, 990: 0.70710678},
            770,
        ),
        (
            "7.1", (440, 550, 660, 770, 880, 990, 1100, 1210),
            {440: 1.0, 660: 0.70710678, 880: 0.5, 1100: 0.5},
            {550: 1.0, 660: 0.70710678, 990: 0.5, 1210: 0.5},
            770,
        ),
    ],
)
@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_verified_multichannel_audio_downmix_routes_all_channels_without_lfe(
    tmp_path, layout, frequencies, left_matrix, right_matrix, omitted_frequency,
):
    source = tmp_path / "surround-source.wav"
    output = tmp_path / "stereo-target.mp4"
    expressions = "|".join(
        f"0.05*sin(2*PI*{frequency}*t)"
        for frequency in frequencies
    )
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            f"aevalsrc={expressions}:s=48000:d=1:c={layout}",
            "-c:a", "pcm_s16le", "-y", str(source),
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source_format = probed_audio_format(source)
    assert source_format.audio is not None
    assert source_format.audio.channels == len(frequencies)
    assert source_format.audio.channel_layout == layout
    target = Format(MediaType.audio, audio=AudioFormat(
        codec="aac", container="mp4", sample_rate=48000,
        channels=2, channel_layout="stereo",
    ))
    inventory = discover_ffmpeg_build()
    verified = verify_ffmpeg_audio_transform(
        source, source_format, target, quality_loss=0.08,
        estimated_latency_ms=10.0, inventory=inventory,
    )
    plan = plan_transforms(
        source_format, target, (verified.capability,),
        instance_resource_budgets={inventory.execution_instance_id: {}},
    )
    result = execute_ffmpeg_plan(plan, source, output, inventory=inventory)

    assert result.verified_steps == 1
    assert result.observed.audio_tracks[0].channels == 2
    assert result.observed.audio_tracks[0].channel_layout == "stereo"

    raw = subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin", "-i", str(output),
            "-map", "0:a:0", "-ar", "48000", "-ac", "2", "-f", "f32le", "pipe:1",
        ],
        check=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    ).stdout
    interleaved = array("f")
    interleaved.frombytes(raw[:len(raw) - len(raw) % 4])
    assert len(interleaved) > 48000
    channels = [interleaved[offset::2] for offset in (0, 1)]

    def amplitude(samples, frequency):
        trim = len(samples) // 10
        steady = samples[trim:-trim]
        omega = 2 * math.pi * frequency / 48000
        real = sum(value * math.cos(omega * index) for index, value in enumerate(steady))
        imag = sum(value * math.sin(omega * index) for index, value in enumerate(steady))
        return 2 * math.hypot(real, imag) / len(steady)

    left, right = channels
    front_left = amplitude(left, 440)
    front_right = amplitude(right, 550)
    assert front_left > 0.025  # Front left, unity gain.
    assert front_right > 0.025  # Front right, unity gain.
    for frequency, gain in left_matrix.items():
        if frequency != 440:
            assert abs(amplitude(left, frequency) / front_left - gain) < 0.08
    for frequency, gain in right_matrix.items():
        if frequency != 550:
            assert abs(amplitude(right, frequency) / front_right - gain) < 0.08
    if omitted_frequency is not None:
        for channel in channels:
            assert amplitude(channel, omitted_frequency) < 0.002  # LFE is intentionally omitted.
    assert all(amplitude(left, frequency) < 0.002 for frequency in set(frequencies) - left_matrix.keys())
    assert all(amplitude(right, frequency) < 0.002 for frequency in set(frequencies) - right_matrix.keys())


@pytest.mark.parametrize("layout", ["4.0", "5.1", "5.1(side)", "7.1"])
@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_multichannel_downmix_limiter_keeps_correlated_full_scale_below_clipping(tmp_path, layout):
    channels = {"4.0": 4, "5.1": 6, "5.1(side)": 6, "7.1": 8}[layout]
    expression = "0.9*sin(2*PI*440*t)"
    expressions = "|".join([expression] * channels)
    source = tmp_path / "correlated-full-scale.wav"
    output = tmp_path / "limited-stereo.mp4"
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            f"aevalsrc={expressions}:s=48000:d=1:c={layout}",
            "-c:a", "pcm_s16le", "-y", str(source),
        ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source_format = probed_audio_format(source)
    target = Format(MediaType.audio, audio=AudioFormat(
        codec="aac", container="mp4", sample_rate=48000,
        channels=2, channel_layout="stereo",
    ))
    inventory = discover_ffmpeg_build()
    verified = verify_ffmpeg_audio_transform(
        source, source_format, target, quality_loss=0.08,
        estimated_latency_ms=10.0, inventory=inventory,
    )
    plan = plan_transforms(
        source_format, target, (verified.capability,),
        instance_resource_budgets={inventory.execution_instance_id: {}},
    )
    execute_ffmpeg_plan(plan, source, output, inventory=inventory)
    raw = subprocess.run(
        ["ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(output),
         "-af", "atrim=start=0.2", "-f", "f32le", "pipe:1"],
        check=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    ).stdout
    samples = array("f")
    samples.frombytes(raw[:len(raw) - len(raw) % 4])
    assert samples
    assert max(abs(sample) for sample in samples) <= 1.0


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_audio_downmix_rejects_unknown_six_channel_layout(tmp_path):
    source = tmp_path / "unknown-layout.mka"
    expressions = "|".join(
        f"0.05*sin(2*PI*{frequency}*t)"
        for frequency in (440, 550, 660, 770, 880, 990)
    )
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            f"aevalsrc={expressions}:s=48000:d=1:c=5.1",
            "-c:a", "pcm_s16le", "-y", str(source),
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source_format = probed_audio_format(source)
    assert source_format.audio is not None
    assert source_format.audio.channels == 6
    assert source_format.audio.channel_layout is None
    target = Format(MediaType.audio, audio=AudioFormat(
        codec="aac", container="mp4", sample_rate=48000,
        channels=2, channel_layout="stereo",
    ))

    with pytest.raises(FfmpegExecutionError, match="No qualified explicit downmix matrix"):
        verify_ffmpeg_audio_transform(
            source, source_format, target, quality_loss=0.08,
            estimated_latency_ms=10.0,
        )


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_verified_sdr_color_conversion_routes_executes_and_probes_output(tmp_path):
    source_path = tmp_path / "bt709-source.mp4"
    output_path = tmp_path / "bt2020-output.mp4"
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            "smptebars=size=128x72:rate=25", "-t", "1", "-vf",
            "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv",
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-color_primaries", "bt709",
            "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv",
            "-y", str(source_path),
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source_format = probed_video_format(source_path)
    assert source_format.video.hdr is False
    source_format.video.container = "mp4"
    evidence = dict(source_format.video.evidence)
    observed_at = datetime.now(timezone.utc).isoformat()
    for name in ("color_primaries", "matrix_coefficients"):
        evidence[name] = PropertyEvidence(
            EvidenceBasis.declared, "requested SDR target contract", observed_at=observed_at,
        )
    target_video = replace(
        source_format.video, color_primaries="bt2020", matrix_coefficients="bt2020nc",
        bitrate_bps=2_000_000, evidence=evidence,
    )
    target_format = Format(MediaType.video, video=target_video)
    inventory = discover_ffmpeg_build()
    verified = verify_ffmpeg_sdr_color_transform(
        source_path, source_format, target_format, quality_loss=0.05,
        estimated_latency_ms=25.0, inventory=inventory,
    )
    plan = plan_transforms(
        source_format, target_format, (verified.capability,),
        instance_resource_budgets={inventory.execution_instance_id: {}},
    )

    result = execute_ffmpeg_plan(plan, source_path, output_path, inventory=inventory)

    assert result.verified_steps == 1
    assert result.observed.video is not None
    assert result.observed.video.color_primaries == "bt2020"
    assert result.observed.video.matrix_coefficients == "bt2020nc"
    assert result.observed.video.transfer_characteristics == "bt709"
    assert result.observed.video.hdr is False

    def decode_rgb(path, *, to_bt709=False):
        filters = []
        if to_bt709:
            filters = [
                "-vf",
                "colorspace=space=bt709:primaries=bt709:trc=bt709:range=tv:format=yuv420p",
            ]
        return subprocess.check_output(
            [
                "ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(path),
                *filters, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1",
            ],
        )

    source_rgb = decode_rgb(source_path)
    output_rgb = decode_rgb(output_path, to_bt709=True)
    assert len(source_rgb) == len(output_rgb) == 128 * 72 * 3
    pixel_errors = sorted(abs(left - right) for left, right in zip(source_rgb, output_rgb))
    mean_error = sum(pixel_errors) / len(pixel_errors)
    p95_error = pixel_errors[int(len(pixel_errors) * 0.95)]
    assert mean_error <= 1.0
    assert p95_error <= 4


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_verified_remux_routes_executes_and_preserves_streams(tmp_path):
    source = tmp_path / "remux-source.mp4"
    output = tmp_path / "remux-target.mkv"
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            "color=c=yellow:s=64x64:r=25", "-frames:v", "2", "-c:v", "mpeg4",
            "-y", str(source),
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source_format = probed_video_format(source)
    source_format.video.container = "mp4"
    target_format = video_format("mpeg4", "mkv")
    inventory = discover_ffmpeg_build()
    verified = verify_ffmpeg_remux_transform(
        source, source_format, target_format, estimated_latency_ms=2.0,
        inventory=inventory,
    )
    planned = plan_transforms(
        source_format, target_format, (verified.capability,),
        instance_resource_budgets={inventory.execution_instance_id: {}},
    )

    result = execute_ffmpeg_plan(planned, source, output, inventory=inventory)

    assert result.verified_steps == 1
    assert result.observed.video is not None and result.observed.video.codec == "mpeg4"
    assert "matroska" in str(result.observed.container)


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
        (source_format,), (target_format,), execution_instance_id="test-instance",
        evidence=TransformEvidence.verified, **_test_verification_evidence(),
    )
    plan = TransformPlan(
        source_format, target_format, (capability,), (source_format, target_format), 0.0, 1.0,
    )

    with pytest.raises(FfmpegExecutionError, match="selected build"):
        execute_ffmpeg_plan(plan, source, tmp_path / "target.mp4")


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_executor_rejects_a_capability_bound_to_another_execution_instance(tmp_path):
    source = tmp_path / "source.mp4"
    source.write_bytes(b"fixture")
    source_format = video_format("mpeg4", "mp4")
    inventory = discover_ffmpeg_build()
    capability = TransformCapability(
        "mpeg4-encode", "ffmpeg", inventory.revision, "video_encode",
        (source_format,), (source_format,), execution_instance_id="other-instance",
        evidence=TransformEvidence.verified, **_test_verification_evidence(),
    )
    plan = TransformPlan(
        source_format, source_format, (capability,), (source_format, source_format), 0.0, 1.0,
    )

    with pytest.raises(FfmpegExecutionError, match="execution instance"):
        execute_ffmpeg_plan(plan, source, tmp_path / "target.mp4", inventory=inventory)
