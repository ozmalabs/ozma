from __future__ import annotations

import shutil
from dataclasses import replace

import pytest

from controller.routing.ffmpeg_provider import (
    FfmpegDiscoveryError,
    _listing,
    _parse_listing,
    discover_ffmpeg_build,
)
from controller.routing.probe import ProbeError


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_inventory_reports_the_selected_build_and_capabilities():
    inventory = discover_ffmpeg_build()

    assert inventory.version
    assert inventory.ffmpeg_path
    assert inventory.ffprobe_path
    assert "mpeg4" in inventory.encoders
    assert "mpeg4" in inventory.decoders
    assert "scale" in inventory.filters
    assert inventory.to_dict()["version"] == inventory.version
    assert inventory.to_dict()["revision"] == inventory.revision
    assert replace(inventory, encoders=inventory.encoders[:-1]).revision != inventory.revision


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_inventory_honors_ozma_binary_overrides(monkeypatch):
    ffmpeg = shutil.which("ffmpeg")
    ffprobe = shutil.which("ffprobe")
    monkeypatch.setenv("OZMA_FFMPEG", ffmpeg)
    monkeypatch.setenv("OZMA_FFPROBE", ffprobe)

    inventory = discover_ffmpeg_build()

    assert inventory.ffmpeg_path == ffmpeg
    assert inventory.ffprobe_path == ffprobe


def test_encoder_decoder_parser_accepts_two_and_three_position_capability_columns():
    captured = """Encoders:
 V..... = Video
 A..... = Audio
 ----------------------
 VA aac AAC encoder
 V.. ffv1 FFmpeg lossless video encoder
 V....D libx264 H.264 encoder
 malformed! ignored
"""

    names = _parse_listing(captured, listing="encoders")

    assert names == ("aac", "ffv1", "libx264")


def test_filter_parser_accepts_two_and_three_position_capability_columns():
    captured = """Filters:
 T. = Timeline support
 ... = Generic
 --------
 T. scale video scaler
 ..C acompressor audio compressor
 TSC overlay video compositor
 not a filter row
"""

    names = _parse_listing(captured, listing="filters")

    assert names == ("acompressor", "overlay", "scale")


@pytest.mark.parametrize("captured", ["", "Encoders:\\n V..... = Video\\n ---\\n broken row\\n"])
def test_empty_or_unrecognized_inventory_is_not_treated_as_known_absence(captured):
    with pytest.raises(FfmpegDiscoveryError, match="empty or unrecognized"):
        _parse_listing(captured, listing="encoders")


def test_unavailable_listing_binary_remains_an_inventory_error(monkeypatch):
    def unavailable(*_args, **_kwargs):
        raise ProbeError("binary unavailable")

    monkeypatch.setattr("controller.routing.ffmpeg_provider.run_bounded_output", unavailable)

    with pytest.raises(FfmpegDiscoveryError, match="Could not inventory FFmpeg -encoders"):
        _listing("/missing/ffmpeg", "-encoders", timeout_seconds=1)
