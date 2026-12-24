from __future__ import annotations

import hashlib
import os
from pathlib import Path
import shutil
import stat
import subprocess

import pytest

from controller.media_hls import (
    HlsPackagingError, configured_hls_root, configured_hls_video_encoder,
    cleanup_expired_hls_packages,
    hls_subtitle_burn_in_support,
    package_hls_vod, remove_hls_package,
)
from controller.routing.formats import SubtitleFormat, VideoFormat


def _make_source(path: Path, *, with_audio: bool) -> None:
    ffmpeg = shutil.which("ffmpeg")
    if ffmpeg is None:
        pytest.skip("FFmpeg is required for the executable HLS qualification.")
    command = [
        ffmpeg, "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
    ]
    if with_audio:
        command.extend(("-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"))
    command.extend(("-t", "4", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "28"))
    if with_audio:
        command.extend(("-c:a", "aac", "-b:a", "96k"))
    command.extend(("-pix_fmt", "yuv420p", "-movflags", "+faststart", "-y", str(path)))
    subprocess.run(command, check=True, timeout=30)


def test_hls_subtitle_support_requires_verified_sdr_and_known_renderable_codec():
    sdr = VideoFormat(codec="h264", hdr=False)
    hdr = VideoFormat(codec="hevc", hdr=True)
    unknown = VideoFormat(codec="h264", hdr=None)
    assert hls_subtitle_burn_in_support(sdr, SubtitleFormat(codec="subrip", kind="text")) == (True, None)
    assert hls_subtitle_burn_in_support(sdr, SubtitleFormat(codec="hdmv_pgs_subtitle", kind="image")) == (True, None)
    supported, reason = hls_subtitle_burn_in_support(sdr, SubtitleFormat(codec="unknown", kind="text"))
    assert supported is False and "not supported" in (reason or "")
    for video in (hdr, unknown, None):
        supported, reason = hls_subtitle_burn_in_support(
            video, SubtitleFormat(codec="subrip", kind="text"),
        )
        assert supported is False and "verified SDR" in (reason or "")


@pytest.mark.parametrize("with_audio", [True, False])
def test_hls_vod_package_has_verified_aligned_private_variants(tmp_path, with_audio):
    source = tmp_path / "source.mp4"
    _make_source(source, with_audio=with_audio)
    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    staging = tmp_path / "hls"
    staging.mkdir(mode=0o700)
    staging.chmod(0o700)

    package = package_hls_vod(
        source, expected_source_sha256=source_hash, source_revision="source-r1",
        staging_root=staging, segment_seconds=2, maximum_variants=2,
        maximum_output_bytes=64 * 1024**2, minimum_free_bytes=0, timeout_seconds=60,
    )

    assert package.source_sha256 == source_hash
    assert package.source_revision == "source-r1"
    assert package.duration_seconds == pytest.approx(4, abs=0.1)
    assert [variant.target_height for variant in package.variants] == [360, 240]
    assert all(variant.segment_count == 2 for variant in package.variants)
    assert package.variants[0].segment_durations == package.variants[1].segment_durations
    assert all(variant.playlist.is_file() for variant in package.variants)
    master = package.master_playlist.read_text()
    assert master.count("#EXT-X-STREAM-INF:") == 2
    assert "360p/index.m3u8" in master and "240p/index.m3u8" in master
    assert (package.root.stat().st_mode & 0o777) == 0o700
    for path in package.root.rglob("*"):
        mode = stat.S_IMODE(path.stat().st_mode)
        assert mode == (0o700 if path.is_dir() else 0o600)


def test_hls_vod_refuses_a_source_hash_mismatch_before_allocating_output(tmp_path):
    source = tmp_path / "source.mp4"
    _make_source(source, with_audio=False)
    staging = tmp_path / "hls"
    staging.mkdir(mode=0o700)
    staging.chmod(0o700)

    with pytest.raises(HlsPackagingError, match="do not match"):
        package_hls_vod(
            source, expected_source_sha256="0" * 64, source_revision="source-r1",
            staging_root=staging, maximum_output_bytes=64 * 1024**2,
            minimum_free_bytes=0,
        )
    assert list(staging.iterdir()) == []
    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    with pytest.raises(HlsPackagingError, match="output size limit"):
        package_hls_vod(
            source, expected_source_sha256=source_hash, source_revision="source-r1",
            staging_root=staging, maximum_output_bytes=100, minimum_free_bytes=0,
            timeout_seconds=60,
        )
    assert list(staging.iterdir()) == []


def test_hls_vod_burns_selected_sdr_text_subtitle_into_each_rendition(tmp_path):
    ffmpeg = shutil.which("ffmpeg")
    if ffmpeg is None:
        pytest.skip("FFmpeg is required for the executable HLS qualification.")
    subtitle_file = tmp_path / "captions.srt"
    subtitle_file.write_text(
        "1\n00:00:00,500 --> 00:00:02,500\nSELECTED CAPTION\n", encoding="utf-8",
    )
    source = tmp_path / "source.mkv"
    subprocess.run([
        ffmpeg, "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
        "-i", str(subtitle_file), "-map", "0:v:0", "-map", "1:a:0", "-map", "2:s:0",
        "-vf", "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv",
        "-t", "4", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "28",
        "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709",
        "-color_range", "tv", "-c:a", "aac", "-c:s", "srt", "-metadata:s:s:0",
        "language=eng", "-y", str(source),
    ], check=True, timeout=30)
    from controller.routing.probe import probe_local_file
    presentation = probe_local_file(source)
    assert presentation.video is not None and presentation.video.hdr is False
    assert len(presentation.subtitle_tracks) == 1
    selected = presentation.subtitle_tracks[0]
    assert selected.stream_index is not None and selected.kind == "text"
    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    staging = tmp_path / "hls"
    staging.mkdir(mode=0o700)
    staging.chmod(0o700)

    package = package_hls_vod(
        source, expected_source_sha256=source_hash, source_revision="source-r1",
        staging_root=staging, segment_seconds=2, maximum_variants=1,
        maximum_output_bytes=64 * 1024**2, minimum_free_bytes=0, timeout_seconds=60,
        subtitle_stream_index=selected.stream_index,
    )

    assert package.subtitle_stream_index == selected.stream_index
    assert package.subtitle_language == "eng"
    assert package.subtitle_kind == "text"
    assert package.variants[0].target_height == 360
    assert "#EXT-X-MEDIA:TYPE=SUBTITLES" not in package.master_playlist.read_text()
    baseline = package_hls_vod(
        source, expected_source_sha256=source_hash, source_revision="source-r1",
        staging_root=staging, segment_seconds=2, maximum_variants=1,
        maximum_output_bytes=64 * 1024**2, minimum_free_bytes=0, timeout_seconds=60,
    )
    def frame(playlist: Path, timestamp: str) -> bytes:
        result = subprocess.run([
            ffmpeg, "-hide_banner", "-loglevel", "error", "-i", str(playlist), "-ss", timestamp,
            "-map", "0:v:0", "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1",
        ], check=True, capture_output=True, timeout=30)
        return result.stdout
    def changed_pixels(timestamp: str) -> int:
        burned_frame = frame(package.variants[0].playlist, timestamp)
        baseline_frame = frame(baseline.variants[0].playlist, timestamp)
        assert len(burned_frame) == len(baseline_frame) == 640 * 360
        # Limit the comparison to the lower caption region; moving test-pattern
        # elements can differ slightly between independently encoded outputs.
        caption_region = 300 * 640
        return sum(
            abs(left - right) > 10
            for left, right in zip(burned_frame[caption_region:], baseline_frame[caption_region:])
        )
    assert changed_pixels("1.5") >= 1000
    assert changed_pixels("0.1") <= 100
    assert changed_pixels("3.0") <= 100


def test_hls_packaging_observes_current_routing_probe_binding(tmp_path, monkeypatch):
    from controller import media_hls
    from controller.routing import probe as routing_probe

    source = tmp_path / "source.mp4"
    source.write_bytes(b"probe binding regression fixture")
    staging = tmp_path / "hls"
    staging.mkdir(mode=0o700)
    staging.chmod(0o700)

    def current_probe(_path):
        raise RuntimeError("current routing probe binding was used")

    monkeypatch.setattr(routing_probe, "probe_local_file", current_probe)
    with pytest.raises(RuntimeError, match="current routing probe binding was used"):
        media_hls.package_hls_vod(
            source,
            expected_source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
            source_revision="source-r1", staging_root=staging,
            maximum_output_bytes=64 * 1024**2, minimum_free_bytes=0,
            timeout_seconds=60,
        )
    assert list(staging.iterdir()) == []


def test_hls_root_configuration_and_cleanup_are_confined_to_private_root(tmp_path):
    root = tmp_path / "hls-root"
    root.mkdir(mode=0o700)
    root.chmod(0o700)
    assert configured_hls_root({"OZMA_MEDIA_HLS_ROOT": str(root)}) == root.resolve()
    with pytest.raises(ValueError, match="absolute"):
        configured_hls_root({"OZMA_MEDIA_HLS_ROOT": "relative"})

    package = root / ("a" * 32)
    package.mkdir(mode=0o700)
    (package / "manifest").write_text("private")
    with pytest.raises(ValueError, match="outside"):
        remove_hls_package(root, tmp_path / package.name)
    assert remove_hls_package(root, package)
    assert not package.exists()


def test_expired_hls_package_cleanup_removes_only_packages_under_configured_root(tmp_path):
    root = tmp_path / "hls-root"
    root.mkdir(mode=0o700)
    root.chmod(0o700)
    package = root / ("b" * 32)
    package.mkdir(mode=0o700)
    (package / "manifest").write_text("expired")
    staging = root / f".building-{package.name}"
    staging.mkdir(mode=0o700)
    outside = tmp_path / ("c" * 32)
    outside.mkdir(mode=0o700)

    class Index:
        def cleanup_hls_sessions(self, *, at=None):
            return (package, outside)

    assert cleanup_expired_hls_packages(Index(), root) == 1
    assert not package.exists()
    assert not staging.exists()
    assert outside.exists()


def test_hls_encoder_configuration_defaults_to_gpu_zero_and_allows_cpu_override():
    assert configured_hls_video_encoder({}) == ("h264_nvenc", 0)
    assert configured_hls_video_encoder({"OZMA_MEDIA_HLS_VIDEO_ENCODER": "libx264"}) == (
        "libx264", None,
    )
    assert configured_hls_video_encoder({"OZMA_MEDIA_HLS_VIDEO_ENCODER": "h264_nvenc"}) == (
        "h264_nvenc", 0,
    )
    assert configured_hls_video_encoder({
        "OZMA_MEDIA_HLS_VIDEO_ENCODER": "h264_nvenc",
        "OZMA_MEDIA_HLS_GPU_INDEX": "1",
    }) == ("h264_nvenc", 1)
    with pytest.raises(ValueError, match="nonnegative GPU index"):
        configured_hls_video_encoder({
            "OZMA_MEDIA_HLS_VIDEO_ENCODER": "h264_nvenc",
            "OZMA_MEDIA_HLS_GPU_INDEX": "-1",
        })
    assert configured_hls_video_encoder({"OZMA_MEDIA_HLS_GPU_INDEX": "0"}) == (
        "h264_nvenc", 0,
    )
    with pytest.raises(ValueError, match="requires the h264_nvenc"):
        configured_hls_video_encoder({
            "OZMA_MEDIA_HLS_VIDEO_ENCODER": "libx264",
            "OZMA_MEDIA_HLS_GPU_INDEX": "0",
        })


def test_nvenc_cuda_allocation_failure_has_a_safe_failure_code(tmp_path, monkeypatch):
    from controller import media_hls

    class FailedProcess:
        returncode = 1

        def poll(self):
            return self.returncode

    observed_environment = {}

    def fail_with_cuda_oom(_command, *, stderr, env, **_kwargs):
        observed_environment.update(env)
        stderr.write(b"CUDA_ERROR_OUT_OF_MEMORY: No capable devices found")
        stderr.flush()
        return FailedProcess()

    stage = tmp_path / "staging"
    stage.mkdir(mode=0o700)
    monkeypatch.setattr(media_hls.subprocess, "Popen", fail_with_cuda_oom)
    with pytest.raises(HlsPackagingError, match="GPU memory or driver resources") as raised:
        media_hls._run_bounded(
            ["ffmpeg"], stage=stage, timeout_seconds=1, max_output_bytes=1024,
            video_encoder="h264_nvenc",
        )
    assert raised.value.code == "NVENC_UNAVAILABLE"
    assert observed_environment["CUDA_DEVICE_ORDER"] == "PCI_BUS_ID"
    assert not (stage / ".ffmpeg.log").exists()


@pytest.mark.skipif(not shutil.which("ffmpeg") or not shutil.which("ffprobe"), reason="FFmpeg tools are unavailable")
def test_hls_nvenc_profile_builds_gpu_zero_command_without_starting_encode(tmp_path, monkeypatch):
    from controller import media_hls
    from controller.routing.ffmpeg_provider import discover_ffmpeg_build

    inventory = discover_ffmpeg_build()
    if "h264_nvenc" not in inventory.encoders:
        pytest.skip("Selected FFmpeg build does not list h264_nvenc")
    source = tmp_path / "source.mp4"
    _make_source(source, with_audio=False)
    staging = tmp_path / "hls"
    staging.mkdir(mode=0o700)
    staging.chmod(0o700)
    captured = {}

    def capture_command(command, **_kwargs):
        captured["command"] = command
        raise RuntimeError("captured before hardware execution")

    monkeypatch.setattr(media_hls, "_run_bounded", capture_command)
    with pytest.raises(RuntimeError, match="captured before hardware execution"):
        package_hls_vod(
            source, expected_source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
            source_revision="source-r1", staging_root=staging,
            maximum_variants=1, maximum_output_bytes=64 * 1024**2,
            minimum_free_bytes=0, build=inventory,
            video_encoder="h264_nvenc", gpu_index=0,
        )
    command = captured["command"]
    assert command[command.index("-c:v") + 1] == "h264_nvenc"
    assert command[command.index("-gpu") + 1] == "0"
    assert command[command.index("-preset") + 1] == "p4"
    assert command[command.index("-g") + 1] == "96"
    assert command[command.index("-forced-idr") + 1] == "1"
