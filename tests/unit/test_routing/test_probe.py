from datetime import datetime, timedelta, timezone
import json

import pytest

from controller.routing.formats import EvidenceBasis
from controller.routing.probe import ProbeError, parse_ffprobe_document, probe_local_file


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
    assert audio["channel_layout"] == "5.1"
    assert audio["evidence"]["codec"]["basis"] == EvidenceBasis.probed.value
    assert subtitle["kind"] == "image"
    assert subtitle["role"] == "SDH"
    assert "requires_burn_in" not in subtitle


def test_probe_does_not_infer_hdr_from_transfer_tag_alone():
    document = {"streams": [{
        "codec_type": "video", "codec_name": "hevc", "color_transfer": "smpte2084",
    }]}
    video = parse_ffprobe_document(document, source_revision="rev", observed_at=NOW).video
    assert video.hdr is None
    assert video.hdr_format is None
    assert "hdr" not in video.evidence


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
