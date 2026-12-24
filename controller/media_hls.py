"""Private, verified HLS VOD packaging for a bounded H.264/AAC ladder."""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import time
from datetime import datetime
from typing import Sequence
from uuid import uuid4

if __package__:
    from .gpu_order import nvenc_child_environment
    from .routing.formats import SubtitleFormat, VideoFormat
    from .routing.ffmpeg_provider import FfmpegBuildInventory, discover_ffmpeg_build
    from .routing.probe import ProbeError, run_bounded_output
else:
    from gpu_order import nvenc_child_environment
    from routing.formats import SubtitleFormat, VideoFormat
    from routing.ffmpeg_provider import FfmpegBuildInventory, discover_ffmpeg_build
    from routing.probe import ProbeError, run_bounded_output


class HlsPackagingError(RuntimeError):
    """A VOD package could not be safely produced or verified."""

    def __init__(self, message: str, *, code: str = "HLS_PACKAGE_FAILED") -> None:
        super().__init__(message)
        self.code = code


@dataclass(frozen=True)
class HlsVariant:
    name: str
    target_height: int
    video_bitrate: int
    audio_bitrate: int
    playlist: Path
    segment_count: int
    segment_durations: tuple[float, ...]


@dataclass(frozen=True)
class HlsVODPackage:
    package_id: str
    root: Path
    master_playlist: Path
    variants: tuple[HlsVariant, ...]
    source_sha256: str
    source_revision: str
    ffmpeg_revision: str
    total_bytes: int
    duration_seconds: float
    segment_seconds: int
    audio_stream_index: int | None
    audio_language: str | None
    subtitle_stream_index: int | None
    subtitle_language: str | None
    subtitle_kind: str | None


def inspect_published_hls_vod(package_root: str | Path, *, expected_total_bytes: int) -> tuple[HlsVariant, ...]:
    """Revalidate the private manifests and segment inventory of a published package."""
    root = Path(package_root)
    try:
        root_info = root.lstat()
    except OSError as exc:
        raise HlsPackagingError("Published HLS package is unavailable.") from exc
    if (
        not root.is_absolute() or not stat.S_ISDIR(root_info.st_mode)
        or root_info.st_mode & 0o077
    ):
        raise HlsPackagingError("Published HLS package is not a private real directory.")

    expected_files = {root / "master.m3u8"}
    try:
        master_info = (root / "master.m3u8").lstat()
        if (
            not stat.S_ISREG(master_info.st_mode) or master_info.st_mode & 0o077
            or master_info.st_size <= 0 or master_info.st_size > 1024 * 1024
        ):
            raise HlsPackagingError("Published HLS master playlist is unsafe.")
        master_text = (root / "master.m3u8").read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise HlsPackagingError("Published HLS master playlist is unavailable.") from exc
    lines = [line.strip() for line in master_text.splitlines() if line.strip()]
    if not lines or lines[0] != "#EXTM3U":
        raise HlsPackagingError("Published HLS master playlist is malformed.")

    stream_rows: list[tuple[int, str]] = []
    for index, line in enumerate(lines):
        if not line.startswith("#EXT-X-STREAM-INF:"):
            continue
        if index + 1 >= len(lines):
            raise HlsPackagingError("Published HLS master playlist is incomplete.")
        uri = lines[index + 1]
        match = re.fullmatch(r"([0-9]{2,4})p/index\.m3u8", uri)
        if match is None:
            raise HlsPackagingError("Published HLS master contains an unsafe variant URI.")
        stream_rows.append((int(match.group(1)), uri))
    if not 1 <= len(stream_rows) <= 3 or len({height for height, _uri in stream_rows}) != len(stream_rows):
        raise HlsPackagingError("Published HLS ladder is empty, oversized, or duplicated.")
    master_uris = [line for line in lines if not line.startswith("#")]
    if master_uris != [uri for _height, uri in stream_rows]:
        raise HlsPackagingError("Published HLS master variant list is inconsistent.")

    ladder = {height: (video, audio) for height, video, audio in _LADDER}
    variants: list[HlsVariant] = []
    expected_directories = {root}
    total_bytes = master_info.st_size
    for height, uri in stream_rows:
        name = f"{height}p"
        directory = root / name
        playlist = directory / "index.m3u8"
        expected_directories.add(directory)
        expected_files.add(playlist)
        try:
            directory_info = directory.lstat()
            playlist_info = playlist.lstat()
            if (
                not stat.S_ISDIR(directory_info.st_mode) or directory_info.st_mode & 0o077
                or not stat.S_ISREG(playlist_info.st_mode) or playlist_info.st_mode & 0o077
                or playlist_info.st_size <= 0 or playlist_info.st_size > 1024 * 1024
            ):
                raise HlsPackagingError("Published HLS variant playlist is unsafe.")
            playlist_lines = [
                line.strip() for line in playlist.read_text(encoding="utf-8").splitlines()
                if line.strip()
            ]
        except (OSError, UnicodeDecodeError) as exc:
            raise HlsPackagingError("Published HLS variant playlist is unavailable.") from exc
        durations = _parse_variant_playlist(playlist, segment_seconds=60)
        segment_names = [line for line in playlist_lines if not line.startswith("#")]
        if len(segment_names) != len(durations):
            raise HlsPackagingError("Published HLS segment list is inconsistent.")
        for segment_name in segment_names:
            if not re.fullmatch(r"segment_[0-9]{5}\.ts", segment_name):
                raise HlsPackagingError("Published HLS segment URI is unsafe.")
            segment_path = directory / segment_name
            expected_files.add(segment_path)
            try:
                segment_info = segment_path.lstat()
            except OSError as exc:
                raise HlsPackagingError("Published HLS segment is unavailable.") from exc
            if (
                not stat.S_ISREG(segment_info.st_mode) or segment_info.st_mode & 0o077
                or segment_info.st_size <= 0
            ):
                raise HlsPackagingError("Published HLS segment is unsafe.")
            total_bytes += segment_info.st_size
        total_bytes += playlist_info.st_size
        video_bitrate, audio_bitrate = ladder.get(height, (height * 2_000, 64_000))
        variants.append(HlsVariant(
            name, height, video_bitrate, audio_bitrate, playlist,
            len(segment_names), durations,
        ))

    actual_files: set[Path] = set()
    actual_directories: set[Path] = {root}
    for path in root.rglob("*"):
        info = path.lstat()
        if stat.S_ISDIR(info.st_mode) and not info.st_mode & 0o077:
            actual_directories.add(path)
        elif stat.S_ISREG(info.st_mode) and not info.st_mode & 0o077:
            actual_files.add(path)
        else:
            raise HlsPackagingError("Published HLS package contains an unsafe filesystem entry.")
    if actual_files != expected_files or actual_directories != expected_directories:
        raise HlsPackagingError("Published HLS package file inventory does not match its manifests.")
    if total_bytes != expected_total_bytes:
        raise HlsPackagingError("Published HLS package size differs from its durable session record.")
    return tuple(variants)


_LADDER = (
    (1080, 5_000_000, 128_000),
    (720, 2_800_000, 128_000),
    (480, 1_400_000, 96_000),
    (360, 800_000, 96_000),
    (240, 400_000, 64_000),
)
_MAX_LOG_BYTES = 512 * 1024
_MAX_OUTPUT_FILES = 100_000
_TEXT_SUBTITLE_CODECS = {"subrip", "srt", "ass", "ssa", "webvtt", "mov_text", "text"}
_IMAGE_SUBTITLE_CODECS = {"dvd_subtitle", "dvb_subtitle", "hdmv_pgs_subtitle", "xsub"}


def hls_subtitle_burn_in_support(
    video: VideoFormat | None, subtitle: SubtitleFormat,
) -> tuple[bool, str | None]:
    """Report the local SDR HLS subtitle burn-in profile for a probed track."""
    if video is None or video.hdr is not False:
        return False, "HLS subtitle burn-in requires verified SDR video."
    if (
        subtitle.kind == "text" and subtitle.codec in _TEXT_SUBTITLE_CODECS
        or subtitle.kind == "image" and subtitle.codec in _IMAGE_SUBTITLE_CODECS
    ):
        return True, None
    return False, "This subtitle format is not supported for HLS burn-in."


def configured_hls_root(environ: dict[str, str] | None = None) -> Path | None:
    env = os.environ if environ is None else environ
    value = env.get("OZMA_MEDIA_HLS_ROOT", "").strip()
    if not value:
        return None
    path = Path(value).expanduser()
    if not path.is_absolute():
        raise ValueError("OZMA_MEDIA_HLS_ROOT must be absolute.")
    try:
        info = path.lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_mode & 0o077:
            raise ValueError("OZMA_MEDIA_HLS_ROOT must be a private real directory.")
        return path.resolve(strict=True)
    except OSError as exc:
        raise ValueError("OZMA_MEDIA_HLS_ROOT is unavailable.") from exc


def configured_hls_video_encoder(environ: dict[str, str] | None = None) -> tuple[str, int | None]:
    """Read the HLS video encoder profile, targeting GPU 0 by default."""
    env = os.environ if environ is None else environ
    encoder = env.get("OZMA_MEDIA_HLS_VIDEO_ENCODER", "h264_nvenc").strip().casefold()
    if encoder == "libx264":
        if "OZMA_MEDIA_HLS_GPU_INDEX" in env:
            raise ValueError("OZMA_MEDIA_HLS_GPU_INDEX requires the h264_nvenc encoder profile")
        return encoder, None
    if encoder != "h264_nvenc":
        raise ValueError("OZMA_MEDIA_HLS_VIDEO_ENCODER must be libx264 or h264_nvenc")
    raw_index = env.get("OZMA_MEDIA_HLS_GPU_INDEX", "0").strip()
    if not re.fullmatch(r"0|[1-9][0-9]{0,2}", raw_index):
        raise ValueError("OZMA_MEDIA_HLS_GPU_INDEX must be a nonnegative GPU index")
    return encoder, int(raw_index)


def remove_hls_package(root: str | Path, package_root: str | Path) -> bool:
    """Remove one package and its matching staging directory below the private root."""
    base = Path(root).resolve(strict=True)
    target = Path(package_root)
    if (
        not target.is_absolute() or target.parent.resolve(strict=True) != base
        or len(target.name) != 32 or any(char not in "0123456789abcdef" for char in target.name)
    ):
        raise ValueError("HLS cleanup target is outside the configured package root.")
    removed = False
    for candidate in (target, base / f".building-{target.name}"):
        try:
            info = candidate.lstat()
        except FileNotFoundError:
            continue
        if not stat.S_ISDIR(info.st_mode):
            raise HlsPackagingError("HLS cleanup target is not a real package directory.")
        shutil.rmtree(candidate)
        removed = True
    return removed


def cleanup_expired_hls_packages(index, root: str | Path, *, at: datetime | None = None) -> int:
    """Delete expired index rows and their package trees under the private HLS root."""
    base = Path(root).resolve(strict=True)
    removed = 0
    for package_root in index.cleanup_hls_sessions(at=at):
        try:
            if package_root.parent.resolve(strict=True) == base:
                removed += int(remove_hls_package(base, package_root))
        except OSError:
            continue
        except (ValueError, HlsPackagingError):
            continue
    return removed


def cleanup_configured_hls_packages(index, *, at: datetime | None = None) -> int:
    """Run HLS cleanup when a valid private package root is configured."""
    root = configured_hls_root()
    if root is None:
        return 0
    return cleanup_expired_hls_packages(index, root, at=at)


def _hash_stable_source(path: Path) -> tuple[str, tuple[int, int, int, int]]:
    try:
        canonical = path.resolve(strict=True)
        fd = os.open(canonical, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    except OSError as exc:
        raise HlsPackagingError("HLS source is unavailable.") from exc
    try:
        before = os.fstat(fd)
        if not stat.S_ISREG(before.st_mode) or before.st_size <= 0:
            raise HlsPackagingError("HLS source must be a non-empty regular file.")
        digest = hashlib.sha256()
        offset = 0
        while offset < before.st_size:
            block = os.pread(fd, min(1024 * 1024, before.st_size - offset), offset)
            if not block:
                raise HlsPackagingError("HLS source changed during hashing.")
            digest.update(block)
            offset += len(block)
        after = os.fstat(fd)
        identity = (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns)
        if identity != (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns):
            raise HlsPackagingError("HLS source changed during hashing.")
        return digest.hexdigest(), identity
    finally:
        os.close(fd)


def _select_ladder(source_height: int, maximum_variants: int) -> tuple[tuple[int, int, int], ...]:
    candidates = tuple(
        (height, video_bitrate, audio_bitrate)
        for height, video_bitrate, audio_bitrate in _LADDER
        if height <= source_height
    )
    if not candidates:
        target = max(2, source_height - source_height % 2)
        candidates = ((target, max(150_000, target * 2_000), 64_000),)
    return candidates[:maximum_variants]


def _directory_usage(root: Path) -> tuple[int, int]:
    total = 0
    count = 0
    for path in root.rglob("*"):
        info = path.lstat()
        count += 1
        if count > _MAX_OUTPUT_FILES:
            raise HlsPackagingError("HLS package created too many files.")
        if stat.S_ISREG(info.st_mode):
            total += info.st_size
        elif not stat.S_ISDIR(info.st_mode):
            raise HlsPackagingError("HLS package contains an unsafe filesystem entry.")
    return total, count


def _privatize_tree(root: Path) -> None:
    for path in root.rglob("*"):
        info = path.lstat()
        if stat.S_ISDIR(info.st_mode):
            path.chmod(0o700)
        elif stat.S_ISREG(info.st_mode):
            path.chmod(0o600)
        else:
            raise HlsPackagingError("HLS package contains an unsafe filesystem entry.")
    root.chmod(0o700)


def _run_bounded(
    command: Sequence[str], *, stage: Path, timeout_seconds: float, max_output_bytes: int,
    video_encoder: str,
) -> None:
    log_path = stage / ".ffmpeg.log"
    child_environment = nvenc_child_environment(video_encoder)
    try:
        with log_path.open("xb") as log_file:
            process = subprocess.Popen(
                list(command), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                stderr=log_file, shell=False, close_fds=True, env=child_environment,
            )
            deadline = time.monotonic() + timeout_seconds
            try:
                while process.poll() is None:
                    if time.monotonic() >= deadline:
                        raise HlsPackagingError("HLS encoding exceeded its time limit.")
                    if log_path.stat().st_size > _MAX_LOG_BYTES:
                        raise HlsPackagingError("HLS encoder diagnostics exceeded their size limit.")
                    total_bytes, _ = _directory_usage(stage)
                    if total_bytes > max_output_bytes:
                        raise HlsPackagingError("HLS package exceeded its output size limit.")
                    time.sleep(0.1)
                if process.returncode != 0:
                    if video_encoder == "h264_nvenc":
                        try:
                            diagnostics = log_path.read_bytes()[:_MAX_LOG_BYTES]
                        except OSError:
                            diagnostics = b""
                        if any(marker in diagnostics for marker in (
                            b"CUDA_ERROR_OUT_OF_MEMORY", b"No capable devices found",
                            b"Cannot load libcuda", b"Cannot load libnvidia-encode",
                            b"OpenEncodeSessionEx failed",
                        )):
                            raise HlsPackagingError(
                                "NVIDIA HLS encoding could not initialize; GPU memory or driver resources may be unavailable.",
                                code="NVENC_UNAVAILABLE",
                            )
                    raise HlsPackagingError("FFmpeg could not create the HLS VOD package.")
            except BaseException:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=2)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
                raise
    except OSError as exc:
        raise HlsPackagingError("FFmpeg could not be started for HLS packaging.") from exc
    finally:
        log_path.unlink(missing_ok=True)


def _parse_variant_playlist(path: Path, *, segment_seconds: int) -> tuple[float, ...]:
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise HlsPackagingError("HLS variant playlist is unavailable or malformed.") from exc
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if (
        not lines or lines[0] != "#EXTM3U"
        or "#EXT-X-PLAYLIST-TYPE:VOD" not in lines
        or "#EXT-X-ENDLIST" not in lines
        or "#EXT-X-INDEPENDENT-SEGMENTS" not in lines
    ):
        raise HlsPackagingError("HLS variant playlist is not a completed independent VOD playlist.")
    durations: list[float] = []
    expecting_segment = False
    for line in lines:
        if line.startswith("#EXTINF:"):
            try:
                duration = float(line.split(":", 1)[1].split(",", 1)[0])
            except ValueError as exc:
                raise HlsPackagingError("HLS segment duration is malformed.") from exc
            if not math.isfinite(duration) or duration <= 0 or duration > segment_seconds + 1:
                raise HlsPackagingError("HLS segment duration is outside the selected profile.")
            durations.append(duration)
            expecting_segment = True
        elif not line.startswith("#"):
            if not expecting_segment or Path(line).is_absolute() or ".." in Path(line).parts:
                raise HlsPackagingError("HLS segment URI is invalid.")
            segment = path.parent / line
            try:
                info = segment.lstat()
            except OSError as exc:
                raise HlsPackagingError("An HLS segment is missing.") from exc
            if not stat.S_ISREG(info.st_mode) or info.st_size <= 0:
                raise HlsPackagingError("HLS segments must be non-empty regular files.")
            expecting_segment = False
    if expecting_segment or not durations:
        raise HlsPackagingError("HLS playlist has an incomplete or empty segment list.")
    return tuple(durations)


def _verify_hls_package(
    stage: Path,
    selected: tuple[tuple[int, int, int], ...],
    *, source_has_audio: bool,
    expected_duration: float | None,
    segment_seconds: int,
    ffprobe: str,
) -> tuple[tuple[HlsVariant, ...], float]:
    master = stage / "master.m3u8"
    try:
        master_text = master.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise HlsPackagingError("HLS master playlist is missing or malformed.") from exc
    master_lines = [line.strip() for line in master_text.splitlines() if line.strip()]
    master_uris = [line for line in master_lines if not line.startswith("#")]
    expected_uris = [f"{height}p/index.m3u8" for height, _video, _audio in selected]
    if (
        master_text.count("#EXT-X-STREAM-INF:") != len(selected)
        or master_uris != expected_uris
    ):
        raise HlsPackagingError("HLS master playlist does not contain the expected ladder.")
    variants: list[HlsVariant] = []
    reference_durations: tuple[float, ...] | None = None
    for height, video_bitrate, audio_bitrate in selected:
        name = f"{height}p"
        playlist = stage / name / "index.m3u8"
        durations = _parse_variant_playlist(playlist, segment_seconds=segment_seconds)
        if reference_durations is None:
            reference_durations = durations
        elif len(durations) != len(reference_durations) or any(
            abs(left - right) > 0.05 for left, right in zip(durations, reference_durations)
        ):
            raise HlsPackagingError("HLS variants do not have aligned segment boundaries.")
        try:
            probe = json.loads(run_bounded_output(
                [ffprobe, "-v", "error", "-show_streams", "-show_format", "-of", "json", str(playlist)],
                15, max_output_bytes=8 * 1024 * 1024,
            ))
        except (ProbeError, json.JSONDecodeError) as exc:
            raise HlsPackagingError("ffprobe could not verify an HLS variant playlist.") from exc
        streams = probe.get("streams") if isinstance(probe, dict) else None
        video = next((
            row for row in streams or ()
            if isinstance(row, dict) and row.get("codec_type") == "video"
        ), None)
        audio = next((
            row for row in streams or ()
            if isinstance(row, dict) and row.get("codec_type") == "audio"
        ), None)
        subtitles = [
            row for row in streams or ()
            if isinstance(row, dict) and row.get("codec_type") == "subtitle"
        ]
        if (
            not isinstance(video, dict) or video.get("codec_name") != "h264"
            or not isinstance(video.get("height"), int) or video["height"] > height
            or subtitles
            or source_has_audio and (not isinstance(audio, dict) or audio.get("codec_name") != "aac")
            or not source_has_audio and audio is not None
        ):
            raise HlsPackagingError("HLS variant codecs or dimensions do not match the profile.")
        variants.append(HlsVariant(
            name=name, target_height=height, video_bitrate=video_bitrate,
            audio_bitrate=audio_bitrate if source_has_audio else 0,
            playlist=playlist, segment_count=len(durations), segment_durations=durations,
        ))
    assert reference_durations is not None
    actual_duration = sum(reference_durations)
    if expected_duration and abs(actual_duration - expected_duration) > max(1.0, expected_duration * 0.03):
        raise HlsPackagingError("HLS package duration does not match its source.")
    return tuple(variants), actual_duration


def package_hls_vod(
    source_path: str | Path,
    *,
    expected_source_sha256: str,
    source_revision: str,
    staging_root: str | Path,
    segment_seconds: int = 4,
    maximum_variants: int = 3,
    maximum_output_bytes: int = 8 * 1024**3,
    minimum_free_bytes: int = 512 * 1024**2,
    timeout_seconds: float = 1800,
    build: FfmpegBuildInventory | None = None,
    package_id: str | None = None,
    audio_stream_index: int | None = None,
    subtitle_stream_index: int | None = None,
    video_encoder: str = "libx264",
    gpu_index: int | None = None,
) -> HlsVODPackage:
    """Transcode a verified source into an atomically published aligned VOD ladder."""
    if (
        not re.fullmatch(r"[0-9a-f]{64}", expected_source_sha256)
        or not source_revision.strip()
        or not 1 <= segment_seconds <= 10
        or not 1 <= maximum_variants <= len(_LADDER)
        or maximum_output_bytes <= 0 or minimum_free_bytes < 0 or timeout_seconds <= 0
        or package_id is not None and (
            len(package_id) != 32 or any(char not in "0123456789abcdef" for char in package_id)
        )
    ):
        raise ValueError("HLS VOD profile or source identity is invalid.")
    if video_encoder not in {"libx264", "h264_nvenc"}:
        raise ValueError("HLS video encoder must be libx264 or h264_nvenc")
    if (video_encoder == "libx264" and gpu_index is not None) or (
        video_encoder == "h264_nvenc" and (
            gpu_index is None or isinstance(gpu_index, bool)
            or not isinstance(gpu_index, int) or gpu_index < 0
        )
    ):
        raise ValueError("HLS NVENC requires an explicit nonnegative GPU index")
    raw_source = Path(source_path)
    try:
        if not stat.S_ISREG(raw_source.lstat().st_mode):
            raise HlsPackagingError("HLS source must be a regular file, not a symlink.")
        source = raw_source.resolve(strict=True)
    except OSError as exc:
        raise HlsPackagingError("HLS source is unavailable.") from exc
    actual_hash, source_identity = _hash_stable_source(source)
    if actual_hash != expected_source_sha256:
        raise HlsPackagingError("HLS source bytes do not match the verified media offer.")
    if __package__:
        from .routing.probe import probe_local_file
    else:
        from routing.probe import probe_local_file
    source_format = probe_local_file(source)
    video = source_format.video
    if video is None or video.width <= 0 or video.height <= 0:
        raise HlsPackagingError("HLS packaging requires a probed video source with known dimensions.")
    source_audio_tracks = tuple(source_format.audio_tracks)
    selected_audio = next((
        track for track in source_audio_tracks
        if audio_stream_index is not None and track.stream_index == audio_stream_index
    ), None) if audio_stream_index is not None else (source_audio_tracks[0] if source_audio_tracks else None)
    if audio_stream_index is not None and selected_audio is None:
        raise HlsPackagingError("Selected HLS audio stream is unavailable or is not an audio track.")
    subtitle_tracks = tuple(source_format.subtitle_tracks)
    selected_subtitle = next((
        track for track in subtitle_tracks
        if subtitle_stream_index is not None and track.stream_index == subtitle_stream_index
    ), None) if subtitle_stream_index is not None else None
    if subtitle_stream_index is not None and selected_subtitle is None:
        raise HlsPackagingError("Selected HLS subtitle stream is unavailable or is not a subtitle track.")
    if selected_subtitle is not None:
        supported, _reason = hls_subtitle_burn_in_support(video, selected_subtitle)
        if not supported:
            raise HlsPackagingError("Selected HLS subtitle format is unsupported for burn-in.")
    source_has_audio = selected_audio is not None
    selected = _select_ladder(video.height, maximum_variants)

    root = Path(staging_root)
    try:
        root_info = root.lstat()
        if not stat.S_ISDIR(root_info.st_mode) or root_info.st_mode & 0o077:
            raise HlsPackagingError("HLS staging root must be a private real directory.")
        canonical_root = root.resolve(strict=True)
        required_free = min(maximum_output_bytes, max(256 * 1024**2, source_identity[2] * 2))
        if shutil.disk_usage(canonical_root).free < required_free + minimum_free_bytes:
            raise HlsPackagingError("HLS staging root lacks the required disk-space reserve.")
    except HlsPackagingError:
        raise
    except OSError as exc:
        raise HlsPackagingError("HLS staging root is unavailable.") from exc

    inventory = build or discover_ffmpeg_build()
    if video_encoder not in inventory.encoders or source_format.video.codec not in inventory.decoders:
        raise HlsPackagingError("The selected FFmpeg build lacks the required H.264 path.")
    package_id = package_id or uuid4().hex
    stage = canonical_root / f".building-{package_id}"
    try:
        stage.mkdir(mode=0o700)
    except FileExistsError as exc:
        raise HlsPackagingError("HLS package staging identity already exists.") from exc
    try:
        maps: list[str] = []
        stream_map: list[str] = []
        # FFmpeg's split filter emits all pads from one filter instance.
        subtitle_input = "[0:v:0]"
        filters: list[str] = []
        if selected_subtitle is not None:
            assert selected_subtitle.stream_index is not None
            if selected_subtitle.kind == "image":
                filters.append(
                    f"[0:v:0][0:{selected_subtitle.stream_index}]overlay[burned]"
                )
            else:
                subtitle_indexes = sorted(
                    track.stream_index for track in subtitle_tracks if track.stream_index is not None
                )
                ordinal = subtitle_indexes.index(selected_subtitle.stream_index)
                escaped_path = str(source).replace("\\", "\\\\").replace(":", "\\:").replace("'", "\\'")
                filters.append(
                    f"[0:v:0]subtitles=filename='{escaped_path}':si={ordinal}[burned]"
                )
            subtitle_input = "[burned]"
        split = f"{subtitle_input}split={len(selected)}" + "".join(f"[vsrc{i}]" for i in range(len(selected)))
        filters.append(split)
        for index, (height, _video_bitrate, _audio_bitrate) in enumerate(selected):
            filters.append(
                f"[vsrc{index}]scale=-2:{height}:force_original_aspect_ratio=decrease:"
                f"force_divisible_by=2,setsar=1[vout{index}]"
            )
            maps.extend(("-map", f"[vout{index}]"))
            if source_has_audio:
                audio_map = f"0:{selected_audio.stream_index}" if selected_audio.stream_index is not None else "0:a:0"
                maps.extend(("-map", audio_map))
                stream_map.append(f"v:{index},a:{index},name:{height}p")
            else:
                stream_map.append(f"v:{index},name:{height}p")
        command = [
            inventory.ffmpeg_path, "-hide_banner", "-loglevel", "error", "-nostdin",
            "-i", str(source), "-filter_complex", ";".join(filters), *maps,
            "-c:v", video_encoder,
        ]
        if video_encoder == "h264_nvenc":
            # NVENC does not reliably honor the forced-keyframe schedule by
            # itself. Bound the GOP as well so the HLS muxer gets cut points.
            gop_frames = max(1, round((video.framerate or 30.0) * segment_seconds))
            command.extend((
                "-gpu", str(gpu_index), "-preset", "p4", "-g", str(gop_frames),
                "-forced-idr", "1",
            ))
        else:
            command.extend(("-preset", "veryfast", "-sc_threshold", "0"))
        command.extend(("-pix_fmt", "yuv420p", "-force_key_frames", f"expr:gte(t,n_forced*{segment_seconds})"))
        for index, (_height, video_bitrate, audio_bitrate) in enumerate(selected):
            command.extend((
                f"-b:v:{index}", str(video_bitrate),
                f"-maxrate:v:{index}", str(int(video_bitrate * 1.08)),
                f"-bufsize:v:{index}", str(video_bitrate * 2),
            ))
            if source_has_audio:
                command.extend((f"-b:a:{index}", str(audio_bitrate)))
        command.extend((
            "-c:a", "aac", "-ar", "48000", "-ac", "2",
            "-f", "hls", "-hls_time", str(segment_seconds),
            "-hls_playlist_type", "vod", "-hls_flags", "independent_segments",
            "-master_pl_name", "master.m3u8", "-var_stream_map", " ".join(stream_map),
            "-hls_segment_filename", str(stage / "%v" / "segment_%05d.ts"),
            str(stage / "%v" / "index.m3u8"),
        ))
        _run_bounded(
            command, stage=stage, timeout_seconds=timeout_seconds,
            max_output_bytes=maximum_output_bytes, video_encoder=video_encoder,
        )
        variants, duration = _verify_hls_package(
            stage, selected, source_has_audio=source_has_audio,
            expected_duration=source_format.duration_ms / 1000 if source_format.duration_ms else None,
            segment_seconds=segment_seconds, ffprobe=inventory.ffprobe_path,
        )
        total_bytes, _ = _directory_usage(stage)
        if total_bytes > maximum_output_bytes:
            raise HlsPackagingError("Verified HLS package exceeds its output size limit.")
        final_source_hash, final_identity = _hash_stable_source(source)
        if final_source_hash != actual_hash or final_identity != source_identity:
            raise HlsPackagingError("HLS source changed while it was being encoded.")
        _privatize_tree(stage)
        final_root = canonical_root / package_id
        os.rename(stage, final_root)
        package_variants = tuple(
            HlsVariant(
                variant.name, variant.target_height, variant.video_bitrate,
                variant.audio_bitrate, final_root / variant.name / "index.m3u8",
                variant.segment_count, variant.segment_durations,
            ) for variant in variants
        )
        return HlsVODPackage(
            package_id=package_id, root=final_root, master_playlist=final_root / "master.m3u8",
            variants=package_variants, source_sha256=actual_hash,
            source_revision=source_revision, ffmpeg_revision=inventory.revision,
            total_bytes=total_bytes, duration_seconds=duration, segment_seconds=segment_seconds,
            audio_stream_index=selected_audio.stream_index if selected_audio else None,
            audio_language=selected_audio.language if selected_audio else None,
            subtitle_stream_index=selected_subtitle.stream_index if selected_subtitle else None,
            subtitle_language=selected_subtitle.language if selected_subtitle else None,
            subtitle_kind=selected_subtitle.kind if selected_subtitle else None,
        )
    except BaseException:
        shutil.rmtree(stage, ignore_errors=True)
        raise
