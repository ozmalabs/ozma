from datetime import datetime, timedelta, timezone
import json

import pytest

from controller.routing.formats import EvidenceBasis
from controller.routing.probe import (
    ProbeError, parse_ffprobe_document, probe_av1_rfc6381_codec, probe_local_file,
)


NOW = datetime(2026, 12, 12, 10, 0, tzinfo=timezone.utc)


def ffprobe_document():
    return {
        "streams": [
            {
                "index": 0,
                "codec_type": "video",
                "codec_name": "hevc",
                "profile": "Main 10",
                "width": 3840,
                "height": 2160,
                "avg_frame_rate": "24000/1001",
                "pix_fmt": "yuv420p10le",
                "color_primaries": "bt2020",
                "color_transfer": "smpte2084",
                "color_space": "bt2020nc",
                "color_range": "tv",
                "side_data_list": [
                    {"side_data_type": "Mastering display metadata", "max_luminance": "1000 cd/m2"},
                    {"side_data_type": "Content light level metadata", "max_content": 1000},
                ],
            },
            {
                "index": 1,
                "codec_type": "audio",
                "codec_name": "eac3",
                "profile": "Dolby Digital Plus",
                "sample_rate": "48000",
                "channels": 6,
                "channel_layout": "5.1",
                "bit_rate": "768000",
                "tags": {"language": "eng"},
                "disposition": {"comment": 0},
            },
            {
                "index": 2,
                "codec_type": "subtitle",
                "codec_name": "hdmv_pgs_subtitle",
                "tags": {"language": "eng"},
                "disposition": {"default": 1, "forced": 0, "hearing_impaired": 1},
            },
        ],
        "format": {"format_name": "matroska,webm", "duration": "125.5"},
    }


def fake_ffprobe(path, payload):
    path.write_text(
        "#!/usr/bin/env python3\n"
        "import sys\n"
        f"sys.stdout.buffer.write({payload!r})\n",
    )
    path.chmod(0o755)
    return path


def test_probe_parser_preserves_video_hdr_and_track_metadata_with_provenance():
    presentation = parse_ffprobe_document(
        ffprobe_document(), source_revision="rev-1", observed_at=NOW,
        evidence_ttl=timedelta(hours=1),
    )
    data = presentation.to_dict()
    video = data["video"]
    audio = data["audio_tracks"][0]
    subtitle = data["subtitle_tracks"][0]

    assert data["source_revision"] == "rev-1"
    assert data["duration_ms"] == 125500
    assert data["evidence"]["duration_ms"]["basis"] == "probed"
    assert video["hdr_format"] == "hdr10"
    assert video["hdr"] is True
    assert video["transfer_characteristics"] == "smpte2084"
    assert video["chroma_subsampling"] == "4:2:0"
    assert video["evidence"]["hdr_format"]["basis"] == "inferred"
    assert video["evidence"]["hdr_format"]["expires_at"] == "2026-12-12T11:00:00Z"
    assert audio["language"] == "eng"
    assert audio["stream_index"] == 1
    assert audio["evidence"]["stream_index"]["basis"] == EvidenceBasis.probed.value
    assert audio["channel_layout"] == "5.1"
    assert audio["evidence"]["codec"]["basis"] == EvidenceBasis.probed.value
    assert subtitle["kind"] == "image"
    assert subtitle["role"] == "SDH"
    assert "requires_burn_in" not in subtitle


@pytest.mark.parametrize(("layout", "expected"), [
    (
        "seq_profile 000 = 0\nseq_level_idx[0] 01010 = 10\nseq_tier[0] 0 = 0\n"
        "high_bitdepth 0 = 0\ntwelve_bit 0 = 0",
        "av01.0.10M.08",
    ),
    (
        "seq_profile = 0 = 000\nseq_level_idx[0] = 10 = 01010\nseq_tier[0] = 0 = 0\n"
        "high_bitdepth = 0 = 0\ntwelve_bit = 0 = 0",
        "av01.0.10M.08",
    ),
    (
        "seq_profile 000 = 0\nseq_level_idx[0] 00001 = 1\nhigh_bitdepth 0 = 0",
        "av01.0.01M.08",
    ),
])
def test_av1_codec_probe_accepts_ffmpeg_trace_headers_layouts(monkeypatch, layout, expected):
    monkeypatch.setattr("controller.routing.probe.shutil.which", lambda _tool: "/usr/bin/ffmpeg")
    monkeypatch.setattr(
        "controller.routing.probe.run_bounded_output",
        lambda *_args, **_kwargs: layout.encode(),
    )

    assert probe_av1_rfc6381_codec("fixture.mp4") == expected


def test_probe_merges_hdr_metadata_reported_on_first_frame():
    document = {
        "streams": [{
            "index": 0, "codec_type": "video", "codec_name": "hevc",
            "width": 1280, "height": 720, "avg_frame_rate": "24/1",
            "pix_fmt": "yuv420p10le", "color_primaries": "bt2020",
            "color_transfer": "smpte2084", "color_space": "bt2020nc", "color_range": "tv",
            "side_data_list": [{
                "side_data_type": "Mastering display metadata", "red_x": "34000/50000",
            }],
        }],
        "frames": [{
            "stream_index": 0,
            "side_data_list": [
                {"side_data_type": "Mastering display metadata", "max_luminance": "10000000/10000"},
                {"side_data_type": "Content light level metadata", "max_content": 1000, "max_average": 400},
            ],
        }],
    }

    video = parse_ffprobe_document(document, source_revision="hdr-frame", observed_at=NOW).video

    assert video is not None
    assert video.hdr_format == "hdr10"
    assert video.mastering_display["red_x"] == "34000/50000"
    assert video.mastering_display["max_luminance"] == "10000000/10000"
    assert video.content_light == {
        "side_data_type": "Content light level metadata", "max_content": 1000, "max_average": 400,
    }
    assert "mastering_display" in video.evidence
    assert "content_light" in video.evidence


def test_probe_preserves_reported_dolby_vision_facts_and_leaves_missing_flags_unknown():
    document = {"streams": [{
        "index": 0, "codec_type": "video", "codec_name": "hevc",
        "width": 3840, "height": 2160, "pix_fmt": "yuv420p10le",
        "side_data_list": [{
            "side_data_type": "DOVI configuration record",
            "dv_profile": 5, "dv_level": 4,
            "dv_bl_signal_compatibility_id": 0,
        }],
    }]}

    video = parse_ffprobe_document(
        document, source_revision="dolby-vision-source-r1", observed_at=NOW,
    ).video

    assert video is not None
    assert video.hdr_format == "dolby_vision"
    assert video.dolby_vision_profile == 5
    assert video.dolby_vision_level == 4
    assert video.dolby_vision_compatibility_id == 0
    assert video.dolby_vision_rpu_present is None
    assert video.dolby_vision_base_layer_present is None
    assert video.dolby_vision_enhancement_layer_present is None
    assert "dolby_vision_profile" in video.evidence
    assert "dolby_vision_level" in video.evidence
    assert "dolby_vision_compatibility_id" in video.evidence
    assert "dolby_vision_rpu_present" not in video.evidence
    assert "dolby_vision_base_layer_present" not in video.evidence
    assert "dolby_vision_enhancement_layer_present" not in video.evidence


def test_probe_parses_explicit_dolby_vision_layer_flags():
    document = {"streams": [{
        "codec_type": "video", "codec_name": "hevc",
        "side_data_list": [{
            "side_data_type": "DOVI configuration record",
            "dv_profile": 5, "rpu_present": "1", "bl_present": True,
            "el_present": "0",
        }],
    }]}

    video = parse_ffprobe_document(
        document, source_revision="dolby-vision-flags-r1", observed_at=NOW,
    ).video

    assert video is not None
    assert video.dolby_vision_rpu_present is True
    assert video.dolby_vision_base_layer_present is True
    assert video.dolby_vision_enhancement_layer_present is False
    assert video.evidence["dolby_vision_rpu_present"].source == "ffprobe"


def test_probe_does_not_infer_hdr_from_transfer_tag_alone():
    document = {"streams": [{
        "codec_type": "video", "codec_name": "hevc", "color_transfer": "smpte2084",
    }]}
    video = parse_ffprobe_document(document, source_revision="rev", observed_at=NOW).video
    assert video.hdr is None
    assert video.hdr_format is None
    assert "hdr" not in video.evidence


def test_probe_classifies_known_sdr_transfer_as_inferred_not_unknown_hdr():
    document = {"streams": [{
        "codec_type": "video", "codec_name": "h264", "color_transfer": "bt709",
    }]}
    video = parse_ffprobe_document(document, source_revision="rev", observed_at=NOW).video
    assert video.hdr is False
    assert video.evidence["hdr"].basis == EvidenceBasis.inferred


def test_local_probe_invokes_ffprobe_without_shell_and_records_stable_revision(tmp_path):
    media = tmp_path / "fixture.mkv"
    media.write_bytes(b"fixture")
    executable = fake_ffprobe(tmp_path / "ffprobe", json.dumps(ffprobe_document()).encode())
    result = probe_local_file(media, ffprobe=str(executable), now=NOW)

    assert result.source_revision.startswith(f"size:{media.stat().st_size}:mtime_ns:")


def test_local_probe_rejects_oversized_output(tmp_path):
    from controller.routing.probe import MAX_PROBE_OUTPUT_BYTES

    media = tmp_path / "large.mkv"
    media.write_bytes(b"fixture")
    executable = fake_ffprobe(tmp_path / "ffprobe-large", b"x" * (MAX_PROBE_OUTPUT_BYTES + 1))

    with pytest.raises(ProbeError, match="size limit"):
        probe_local_file(media, ffprobe=str(executable), now=NOW)


def test_local_probe_enforces_timeout(tmp_path):
    media = tmp_path / "slow.mkv"
    media.write_bytes(b"fixture")
    executable = tmp_path / "ffprobe-slow"
    executable.write_text("#!/usr/bin/env python3\nimport time\ntime.sleep(2)\n")
    executable.chmod(0o755)

    with pytest.raises(ProbeError, match="time limit"):
        probe_local_file(media, ffprobe=str(executable), timeout_seconds=0.05, now=NOW)


def test_local_probe_rejects_source_changed_during_inspection(tmp_path):
    media = tmp_path / "changing.mkv"
    media.write_bytes(b"fixture")
    executable = tmp_path / "ffprobe-mutating"
    payload = json.dumps(ffprobe_document()).encode()
    executable.write_text(
        "#!/usr/bin/env python3\n"
        "import sys\n"
        "open(sys.argv[-1], 'ab').write(b'changed')\n"
        f"sys.stdout.buffer.write({payload!r})\n",
    )
    executable.chmod(0o755)

    with pytest.raises(ProbeError, match="changed during probing"):
        probe_local_file(media, ffprobe=str(executable), now=NOW)
