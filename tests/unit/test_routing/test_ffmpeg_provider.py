from __future__ import annotations

import shutil
from dataclasses import replace

import pytest

from controller.routing.ffmpeg_provider import discover_ffmpeg_build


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
