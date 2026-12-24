from datetime import datetime, timezone
import json
import os
from pathlib import Path
import shutil
import subprocess

from jsonschema import Draft202012Validator, FormatChecker
import pytest

from controller.routing.formats import (
    EvidenceBasis, Format, MediaPresentationFormat, PropertyEvidence, SubtitleFormat, VideoFormat,
)
from controller.routing.ffmpeg_executor import verify_ffmpeg_sdr_color_transform
from controller.routing.ffmpeg_provider import discover_ffmpeg_build
from controller.routing.probe import parse_ffprobe_document
from controller.routing.sdk_media_profile import (
    MEDIA_FORMAT_SCHEMA, to_sdk_media_format, to_sdk_transform_capability,
)
from controller.routing.model import MediaType
from controller.routing.transforms import TransformCapability, TransformEvidence


SDK_ROOT = Path(os.environ.get("OZMA_SDK_COHERENCE", Path(__file__).resolve().parents[3] / "sdk"))
SDK_FORMAT_SCHEMA = SDK_ROOT / "spec/schemas/media/format-v1.schema.json"
NOW = datetime.now(timezone.utc)


def test_ffprobe_presentation_adapts_to_the_pinned_sdk_media_format():
    document = {
        "streams": [
            {
                "index": 0, "codec_type": "video", "codec_name": "h264",
                "profile": "High", "level": 40, "width": 1280, "height": 720,
                "avg_frame_rate": "30000/1001", "pix_fmt": "yuv420p",
                "color_primaries": "bt709", "color_transfer": "bt709",
                "color_space": "bt709", "color_range": "tv",
            },
            {
                "index": 1, "codec_type": "audio", "codec_name": "aac",
                "profile": "LC", "sample_rate": "48000", "channels": 2,
                "channel_layout": "stereo", "bit_rate": "128000",
                "tags": {"language": "eng"}, "disposition": {"default": 1},
            },
            {
                "index": 2, "codec_type": "subtitle", "codec_name": "subrip",
                "tags": {"language": "eng"}, "disposition": {"forced": 1},
            },
        ],
        "format": {"format_name": "mp4", "duration": "12"},
    }
    observed = parse_ffprobe_document(document, source_revision="sha256:fixture", observed_at=NOW)
    sdk_format = to_sdk_media_format(observed)

    schema = json.loads(SDK_FORMAT_SCHEMA.read_text())
    Draft202012Validator(schema, format_checker=FormatChecker()).validate(sdk_format)
    assert sdk_format["schema"] == MEDIA_FORMAT_SCHEMA
    video = sdk_format["tracks"][0]
    assert video["width"]["value"] == 1280
    assert video["color"]["primaries"]["value"] == "bt709"
    assert video["hdr"]["present"]["state"] == "known"
    assert video["hdr"]["present"]["value"] is False
    assert video["hdr"]["present"]["evidence"]["basis"] == "inferred"
    assert video["hdr"]["format"]["state"] == "unknown"
    assert sdk_format["tracks"][1]["language"]["value"] == "eng"
    assert sdk_format["tracks"][2]["representation"]["value"] == "text"


def test_runtime_defaults_without_evidence_are_exported_as_unknown():
    sdk_format = to_sdk_media_format(MediaPresentationFormat(
        source_revision="source:r1", video=VideoFormat(),
    ))
    Draft202012Validator(json.loads(SDK_FORMAT_SCHEMA.read_text())).validate(sdk_format)
    video = sdk_format["tracks"][0]
    assert video["codec"] == {"state": "unknown", "reason": "not_observed"}
    assert video["hdr"]["present"] == {"state": "unknown", "reason": "not_observed"}


def test_dolby_vision_facts_keep_ffprobe_evidence_and_unknown_layer_flags():
    observed = parse_ffprobe_document({"streams": [{
        "index": 0, "codec_type": "video", "codec_name": "hevc",
        "width": 3840, "height": 2160, "pix_fmt": "yuv420p10le",
        "side_data_list": [{
            "side_data_type": "DOVI configuration record",
            "dv_profile": 5, "dv_level": 4,
            "dv_bl_signal_compatibility_id": 0,
        }],
    }]}, source_revision="fixture:dolby-vision-profile5:r1", observed_at=NOW)
    sdk_format = to_sdk_media_format(observed)
    Draft202012Validator(json.loads(SDK_FORMAT_SCHEMA.read_text())).validate(sdk_format)
    hdr = sdk_format["tracks"][0]["hdr"]

    for name, expected in (
        ("dolby_vision_profile", 5),
        ("dolby_vision_level", 4),
        ("dolby_vision_compatibility_id", 0),
    ):
        assert hdr[name]["state"] == "known"
        assert hdr[name]["value"] == expected
        assert hdr[name]["evidence"]["source"] == "ffprobe"
    for name in (
        "dolby_vision_rpu_present",
        "dolby_vision_base_layer_present",
        "dolby_vision_enhancement_layer_present",
    ):
        assert hdr[name] == {"state": "unknown", "reason": "not_observed"}


def test_runtime_sdk_projection_requires_source_revision():
    with pytest.raises(ValueError, match="source revision"):
        to_sdk_media_format(MediaPresentationFormat())


def test_runtime_sdk_projection_rejects_duplicate_track_ids():
    subtitle = SubtitleFormat(codec="subrip", stream_index=2)
    observed = MediaPresentationFormat(
        source_revision="sha256:duplicate-track-fixture",
        subtitle_tracks=(subtitle, subtitle),
    )
    with pytest.raises(ValueError, match="unique track IDs"):
        to_sdk_media_format(observed)


def test_verified_transform_adapts_to_sdk_schema_with_evidence_and_resource_units():
    source = Format(media_type=MediaType.video, video=VideoFormat(
        codec="h264", width=1280, height=720, framerate=30,
        color_primaries="bt709", transfer_characteristics="bt709",
        matrix_coefficients="bt709",
    ))
    target = Format(media_type=MediaType.video, video=VideoFormat(
        codec="h264", width=1280, height=720, framerate=30,
        color_primaries="bt2020", transfer_characteristics="bt709",
        matrix_coefficients="bt2020nc",
    ))
    capability = TransformCapability(
        id="ffmpeg-colorspace", provider="ffmpeg", revision="build-r1",
        operation="video_color_convert", inputs=(source,), outputs=(target,),
        execution_instance_id="ffmpeg:/usr/bin/ffmpeg:build-r1",
        evidence=TransformEvidence.verified, quality_loss=0.02,
        latency_ms=12.2, resources={"cpu_cores": 1},
        latency_evidence=PropertyEvidence(EvidenceBasis.declared, "fixture:estimated-latency", observed_at=NOW.isoformat()),
        verification_evidence=PropertyEvidence(EvidenceBasis.measured, "ffprobe", observed_at=NOW.isoformat()),
        verification_scope="synthetic-sdr-fixture:ffmpeg-build-r1",
        quality_loss_evidence=PropertyEvidence(EvidenceBasis.measured, "fixture:quality-bound", observed_at=NOW.isoformat()),
    )
    latency_evidence = PropertyEvidence(
        EvidenceBasis.declared, "fixture:estimated-latency", observed_at=NOW.isoformat(),
    )

    profile = to_sdk_transform_capability(
        capability, latency_evidence=latency_evidence,
        verification_scope="synthetic-sdr-fixture:ffmpeg-build-r1",
        verification_evidence={
            "source": "ffmpeg-probe-roundtrip", "observed_at": NOW.isoformat(),
            "reference": "fixture:color-roundtrip",
        },
    )
    schema = json.loads((SDK_FORMAT_SCHEMA.parent / "transform-capability-v1.schema.json").read_text())
    Draft202012Validator(schema, format_checker=FormatChecker()).validate(profile)

    assert profile["operation"] == "color_convert"
    assert profile["execution_instance"] == capability.execution_instance_id
    assert profile["latency"]["estimate_ms"] == 13
    assert profile["resources"][0]["unit"] == "cpu_cores"
    color_effects = {
        item["property"]: item for item in profile["effects"] if item["effect"] == "change"
    }
    assert color_effects["video.color_primaries"]["quality_loss"] == "not_applicable"
    assert color_effects["quality.perceptual"]["quality_loss_bound"] == 0.02
    assert color_effects["video.matrix_coefficients"]["effect"] == "change"


def test_verified_subtitle_transform_adapts_to_sdk_schema():
    source = Format(MediaType.subtitle, subtitle=SubtitleFormat(codec="subrip", kind="text"))
    target = Format(MediaType.subtitle, subtitle=SubtitleFormat(codec="ass", kind="text"))
    evidence = PropertyEvidence(EvidenceBasis.measured, "subtitle-fixture", observed_at=NOW.isoformat())
    capability = TransformCapability(
        id="ffmpeg-ass-subtitle-convert", provider="ffmpeg", revision="build-r1",
        operation="subtitle_convert", inputs=(source,), outputs=(target,),
        execution_instance_id="ffmpeg:/usr/bin/ffmpeg:build-r1",
        evidence=TransformEvidence.verified, quality_loss=0.01, latency_ms=5,
        latency_evidence=PropertyEvidence(EvidenceBasis.declared, "fixture:latency", observed_at=NOW.isoformat()),
        verification_evidence=evidence,
        verification_scope="synthetic-srt-sidecar:ffmpeg-build-r1",
        quality_loss_evidence=evidence,
    )

    profile = to_sdk_transform_capability(capability)
    schema = json.loads((SDK_FORMAT_SCHEMA.parent / "transform-capability-v1.schema.json").read_text())
    Draft202012Validator(schema, format_checker=FormatChecker()).validate(profile)

    assert profile["operation"] == "subtitle_convert"
    assert profile["input"]["track_kind"] == "subtitle"
    assert profile["output"]["properties"]["codec"] == "ass"


def test_verified_subtitle_burn_in_adapts_selection_and_track_removal_to_sdk_schema():
    subtitle = SubtitleFormat(
        codec="subrip", kind="text", language="eng", role="forced", stream_index=2,
    )
    video = VideoFormat(codec="h264", width=1280, height=720, framerate=25, hdr=False)
    source = Format(
        MediaType.video, video=video, subtitle_tracks=(subtitle,),
        selected_subtitle_stream_index=2,
    )
    target = Format(MediaType.video, video=video, subtitle_tracks=())
    evidence = PropertyEvidence(EvidenceBasis.measured, "burn-in-fixture", observed_at=NOW.isoformat())
    capability = TransformCapability(
        id="ffmpeg-subtitle-burn-in", provider="ffmpeg", revision="build-r1",
        operation="subtitle_burn_in", inputs=(source,), outputs=(target,),
        execution_instance_id="ffmpeg:/usr/bin/ffmpeg:build-r1",
        evidence=TransformEvidence.verified, quality_loss=0.1, latency_ms=20,
        latency_evidence=PropertyEvidence(EvidenceBasis.declared, "fixture:latency", observed_at=NOW.isoformat()),
        verification_evidence=evidence,
        verification_scope="synthetic-embedded-subtitle:ffmpeg-build-r1",
        quality_loss_evidence=evidence,
    )

    profile = to_sdk_transform_capability(capability)
    schema = json.loads((SDK_FORMAT_SCHEMA.parent / "transform-capability-v1.schema.json").read_text())
    Draft202012Validator(schema, format_checker=FormatChecker()).validate(profile)

    assert profile["operation"] == "subtitle_burn_in"
    assert profile["input"]["properties"]["selected_subtitle_stream_index"] == 2
    assert profile["input"]["properties"]["subtitle_tracks"] == ["2:subrip:text:eng:forced"]
    assert profile["output"]["properties"]["subtitle_tracks"] == "none"


def test_sdk_transform_projection_refuses_unproven_latency_and_missing_instance():
    format_value = Format(media_type=MediaType.video, video=VideoFormat(codec="h264"))
    capability = TransformCapability(
        id="pass", provider="engine", revision="r1", operation="passthrough",
        inputs=(format_value,), outputs=(format_value,), evidence=TransformEvidence.declared,
        execution_instance_id="engine:one",
    )
    with pytest.raises(ValueError, match="latency evidence"):
        to_sdk_transform_capability(capability, latency_evidence={})

    without_instance = TransformCapability(
        id="pass", provider="engine", revision="r1", operation="passthrough",
        inputs=(format_value,), outputs=(format_value,), evidence=TransformEvidence.declared,
        execution_instance_id=None,
    )
    with pytest.raises(ValueError, match="execution instance"):
        to_sdk_transform_capability(
            without_instance,
            latency_evidence={"source": "fixture", "observed_at": NOW.isoformat()},
        )


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_verified_ffmpeg_color_transform_projects_its_real_probe_evidence(tmp_path):
    source_path = tmp_path / "bt709-source.mp4"
    subprocess.run(
        [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
            "smptebars=size=128x72:rate=25", "-t", "1", "-vf",
            "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv",
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-color_primaries", "bt709",
            "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv",
            "-y", str(source_path),
        ], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    source = parse_ffprobe_document(
        json.loads(subprocess.run(
            ["ffprobe", "-v", "error", "-show_streams", "-show_format", "-of", "json", str(source_path)],
            check=True, capture_output=True, text=True,
        ).stdout),
        source_revision="fixture:smptebars:bt709", observed_at=NOW,
    )
    assert source.video is not None and source.video.hdr is False
    source_video = source.video
    source_video.container = "mp4"
    target_evidence = dict(source_video.evidence)
    target_evidence["color_primaries"] = PropertyEvidence(
        EvidenceBasis.declared, "fixture:requested-bt2020-output", observed_at=NOW.isoformat(),
    )
    target_evidence["matrix_coefficients"] = PropertyEvidence(
        EvidenceBasis.declared, "fixture:requested-bt2020-output", observed_at=NOW.isoformat(),
    )
    target_video = VideoFormat(
        **{**source_video.__dict__, "color_primaries": "bt2020", "matrix_coefficients": "bt2020nc",
           "evidence": target_evidence}
    )
    verified = verify_ffmpeg_sdr_color_transform(
        source_path, Format(MediaType.video, video=source_video),
        Format(MediaType.video, video=target_video), quality_loss=0.02,
        estimated_latency_ms=1500, inventory=discover_ffmpeg_build(),
    )
    observed_at = verified.observed_output.evidence["container"].observed_at
    evidence = PropertyEvidence(
        EvidenceBasis.declared, "verifier:configured-latency-estimate", observed_at=observed_at,
    )

    profile = to_sdk_transform_capability(
        verified.capability, latency_evidence=evidence,
        verification_scope=f"synthetic-sdr-fixture:{verified.capability.revision}",
        verification_evidence=verified.observed_output.video.evidence["codec"],
    )
    schema = json.loads((SDK_FORMAT_SCHEMA.parent / "transform-capability-v1.schema.json").read_text())
    Draft202012Validator(schema, format_checker=FormatChecker()).validate(profile)
    assert profile["verification"]["evidence"]["source"] == "ffprobe"
    assert profile["verification"]["scope"].startswith("synthetic-sdr-fixture:")
