# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Execute durable offline media optimization jobs without replacing sources."""

from __future__ import annotations

import argparse
import asyncio
from datetime import datetime, timedelta, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import shutil
from fractions import Fraction
import time
from typing import Callable

from .media_index import CatalogError, MediaIndex, OptimizationAuthorizationError
from .media_optimization import (
    MediaSignature, OptimizationDisposition, OptimizationJob,
    OptimizationJobState, TrackSignature, assess_optimization_candidate,
)


class OptimizationWorkerError(RuntimeError):
    """An optimization could not be safely executed or published."""


class OptimizationCancelled(RuntimeError):
    """An active process observed a durable cancellation request."""


def run_optimization_job(
    index: MediaIndex,
    job_id: str,
    *,
    ffmpeg: str | Path,
    ffprobe: str | Path,
    vmaf: str | Path,
    model: str | Path,
    preset: int = 7,
    crf: int = 30,
    recover_stale_after_seconds: int = 900,
) -> OptimizationJob:
    """Encode, measure, admit, and atomically publish a derived rendition.

    This profile retains the source and only supports the policy's explicit
    1080p BT.709 SDR H.264-to-AV1 contract. Catalog offer publication remains
    a separate verified-readback step.
    """
    job = index.get_optimization_job(job_id)
    if job is None:
        raise OptimizationWorkerError("Optimization job is unavailable.")
    if job.state in {
        OptimizationJobState.published, OptimizationJobState.skipped,
        OptimizationJobState.rejected, OptimizationJobState.cancelled,
    }:
        return job
    if recover_stale_after_seconds < 60:
        raise ValueError("Optimization recovery interval must be at least 60 seconds.")

    candidate = _prepare_layout(job)
    if job.cancel_requested:
        destination = job.destination_root.resolve(strict=True).joinpath(
            *Path(job.relative_destination).parts,
        )
        if job.state == OptimizationJobState.qualified and (destination.exists() or destination.is_symlink()):
            _publish_qualified_candidate(index, job, candidate)
            return index.get_optimization_job(job_id)  # type: ignore[return-value]
        recover_before = None
        if job.state == OptimizationJobState.running:
            recover_before = datetime.now(timezone.utc) - timedelta(seconds=recover_stale_after_seconds)
        index.mark_optimization_running(job_id, recover_before=recover_before)
        _cleanup_staging(job)
        return index.finish_optimization_cancel(job_id)
    if job.state == OptimizationJobState.qualified:
        _publish_qualified_candidate(index, job, candidate)
        return index.get_optimization_job(job_id)  # type: ignore[return-value]

    tools = [Path(ffmpeg), Path(ffprobe), Path(vmaf), Path(model)]
    if not all(path.is_file() for path in tools) or not all(os.access(path, os.R_OK) for path in tools):
        raise OptimizationWorkerError("Optimization tools or quality model are unavailable.")
    if not all(os.access(path, os.X_OK) for path in tools[:3]):
        raise OptimizationWorkerError("Optimization executables are not runnable.")

    recover_before = None
    if job.state == OptimizationJobState.running:
        recover_before = datetime.now(timezone.utc) - timedelta(seconds=recover_stale_after_seconds)
    job = index.mark_optimization_running(job_id, recover_before=recover_before)
    def heartbeat() -> None:
        current = index.touch_optimization_running(job_id)
        if current.cancel_requested:
            raise OptimizationCancelled("Optimization cancellation was requested.")
    try:
        heartbeat()
        source_digest = _sha256(job.source_path)
        source_info = job.source_path.lstat()
        if source_info.st_size != job.expected_size_bytes or source_digest != job.source_sha256:
            raise OptimizationWorkerError("Optimization source revision or content changed before execution.")
        source_probe = _probe(str(tools[1]), job.source_path, heartbeat=heartbeat)
        source_video = next(
            row for row in source_probe["streams"] if row["codec_type"] == "video"
        )
        if source_video["codec_name"].casefold() == job.target_video_codec.casefold():
            return index.record_optimization_assessment(job_id, {
                "disposition": "skipped", "size_savings_fraction": 0.0,
                "mean_vmaf": None, "reasons": ["source_already_uses_target_codec"],
            })
        required_scratch = _estimated_scratch_bytes(source_probe) + job.max_output_bytes + job.minimum_free_bytes
        if shutil.disk_usage(job.staging_root).free < required_scratch:
            raise OptimizationWorkerError("Optimization staging volume lacks estimated scratch-space headroom.")
        heartbeat()
        with tempfile.TemporaryDirectory(prefix=f".ozma-vmaf-{job.job_id}-", dir=job.staging_root) as temp_name:
            temporary = Path(temp_name)
            ffmpeg_path, ffprobe_path, vmaf_path, model_path = map(str, tools)
            _run([
                ffmpeg_path, "-hide_banner", "-loglevel", "error", "-i", str(job.source_path),
                "-map", "0:v:0", "-map", "0:a?", "-map", "0:s?", "-map_metadata", "0",
                "-map_chapters", "0", "-c:v", "libsvtav1", "-preset", str(preset),
                "-crf", str(crf), "-pix_fmt", "yuv420p", "-c:a", "copy", "-c:s", "copy",
                "-y", str(candidate),
            ], heartbeat=heartbeat)
            if _sha256(job.source_path) != job.source_sha256:
                raise OptimizationWorkerError("Optimization source changed during encoding.")
            candidate_probe = _probe(ffprobe_path, candidate, heartbeat=heartbeat)
            reference = temporary / "reference.y4m"
            distorted = temporary / "distorted.y4m"
            for path, output in ((job.source_path, reference), (candidate, distorted)):
                _run([
                    ffmpeg_path, "-hide_banner", "-loglevel", "error", "-i", str(path),
                    "-map", "0:v:0", "-pix_fmt", "yuv420p", "-f", "yuv4mpegpipe", "-y", str(output),
                ], heartbeat=heartbeat)
            metrics_path = temporary / "vmaf.json"
            _run([
                vmaf_path, "--reference", str(reference), "--distorted", str(distorted),
                "--model", f"path={model_path}", "--json", "--threads", "4", "--quiet",
                "--output", str(metrics_path),
            ], heartbeat=heartbeat)
            if _sha256(job.source_path) != job.source_sha256:
                raise OptimizationWorkerError("Optimization source changed during quality measurement.")
            try:
                metrics = json.loads(metrics_path.read_text())
                mean_vmaf = float(metrics["pooled_metrics"]["vmaf"]["mean"])
            except (OSError, ValueError, KeyError, TypeError, json.JSONDecodeError) as exc:
                raise OptimizationWorkerError("VMAF output is missing or malformed.") from exc

        assessment = assess_optimization_candidate(
            _signature(job.source_path, source_probe),
            _signature(candidate, candidate_probe),
            mean_vmaf=mean_vmaf, target_video_codec=job.target_video_codec,
            minimum_savings_fraction=job.minimum_savings_fraction,
            minimum_mean_vmaf=job.minimum_mean_vmaf,
        )
        if assessment.disposition != OptimizationDisposition.accepted:
            _remove_regular_file(candidate)
            return index.record_optimization_assessment(job_id, assessment.to_dict())
        candidate_digest = _sha256(candidate)
        index.record_optimization_assessment(
            job_id, assessment.to_dict(), candidate_sha256=candidate_digest,
        )
        _publish_qualified_candidate(index, index.get_optimization_job(job_id), candidate)  # type: ignore[arg-type]
        completed = index.get_optimization_job(job_id)
        if completed is None:
            raise OptimizationWorkerError("Optimization job disappeared after publication.")
        return completed
    except OptimizationCancelled:
        _cleanup_staging(job)
        return index.finish_optimization_cancel(job_id)
    except OptimizationAuthorizationError:
        _cleanup_staging(job)
        return index.reject_optimization_authorization(job_id)
    except (OSError, subprocess.SubprocessError, CatalogError, ValueError, OptimizationWorkerError) as exc:
        current = index.get_optimization_job(job_id)
        if current is not None and current.cancel_requested:
            _cleanup_staging(job)
            return index.finish_optimization_cancel(job_id)
        if current is not None and current.state in {OptimizationJobState.running, OptimizationJobState.qualified}:
            index.mark_optimization_failed(job_id, str(exc))
        if isinstance(exc, OptimizationWorkerError):
            raise
        raise OptimizationWorkerError("Optimization execution failed safely.") from exc


def run_optimization_batch(
    index: MediaIndex,
    *,
    ffmpeg: str | Path,
    ffprobe: str | Path,
    vmaf: str | Path,
    model: str | Path,
    batch_size: int = 4,
    stale_after_seconds: int = 900,
    retry_failed_after_seconds: int = 300,
    now: datetime | None = None,
) -> dict[str, int]:
    """Process a bounded serial batch and recover eligible stale job states."""
    if not 1 <= batch_size <= 100:
        raise ValueError("Optimization batch size must be between one and one hundred.")
    if stale_after_seconds < 60 or retry_failed_after_seconds < 60:
        raise ValueError("Optimization recovery and retry intervals must be at least 60 seconds.")
    checked_at = now or datetime.now(timezone.utc)
    if checked_at.tzinfo is None or checked_at.utcoffset() is None:
        raise ValueError("Optimization batch time must include a timezone.")
    stale_before = checked_at - timedelta(seconds=stale_after_seconds)
    failed_before = checked_at - timedelta(seconds=retry_failed_after_seconds)
    jobs = index.list_runnable_optimization_jobs(
        stale_before=stale_before, failed_before=failed_before, limit=batch_size,
    )
    report = {
        "examined": len(jobs), "published": 0, "skipped": 0,
        "rejected": 0, "cancelled": 0, "failed": 0, "deferred": 0,
    }
    for queued in jobs:
        try:
            result = run_optimization_job(
                index, queued.job_id, ffmpeg=ffmpeg, ffprobe=ffprobe,
                vmaf=vmaf, model=model, recover_stale_after_seconds=stale_after_seconds,
            )
        except OptimizationAuthorizationError:
            latest = index.reject_optimization_authorization(queued.job_id)
            if latest.state == OptimizationJobState.rejected:
                report["rejected"] += 1
            continue
        except CatalogError:
            # A peer worker claimed the item after this bounded read.
            report["deferred"] += 1
            continue
        except OptimizationWorkerError:
            latest = index.get_optimization_job(queued.job_id)
            if latest is not None and latest.state == OptimizationJobState.failed:
                report["failed"] += 1
            else:
                report["deferred"] += 1
            continue
        if result.state == OptimizationJobState.published:
            report["published"] += 1
        elif result.state == OptimizationJobState.skipped:
            report["skipped"] += 1
        elif result.state == OptimizationJobState.rejected:
            report["rejected"] += 1
        elif result.state == OptimizationJobState.cancelled:
            report["cancelled"] += 1
        else:
            report["deferred"] += 1
    return report


def _prepare_layout(job: OptimizationJob) -> Path:
    source = job.source_path
    stage = job.staging_root
    destination_root = job.destination_root
    for root in (source.parent, stage, destination_root):
        try:
            info = root.lstat()
        except OSError as exc:
            raise OptimizationWorkerError("Optimization source or output directory is unavailable.") from exc
        if root == source.parent:
            if not stat.S_ISDIR(info.st_mode):
                raise OptimizationWorkerError("Optimization source parent is unsafe.")
        elif not stat.S_ISDIR(info.st_mode):
            raise OptimizationWorkerError("Optimization staging and destination roots must be real directories.")
    source_info = source.lstat()
    if not stat.S_ISREG(source_info.st_mode):
        raise OptimizationWorkerError("Optimization source must be a regular file.")
    stage_real = stage.resolve(strict=True)
    destination_real = destination_root.resolve(strict=True)
    if stage_real == destination_real or destination_real in stage_real.parents:
        raise OptimizationWorkerError("Optimization staging must be outside the destination scan root.")
    destination = destination_real.joinpath(*Path(job.relative_destination).parts)
    parent = destination.parent
    try:
        parent_info = parent.lstat()
    except OSError as exc:
        raise OptimizationWorkerError("Optimization destination parent must already exist.") from exc
    if not stat.S_ISDIR(parent_info.st_mode) or parent_info.st_dev != stage.lstat().st_dev:
        raise OptimizationWorkerError("Optimization staging and destination must share a safe filesystem.")
    current = destination_real
    for part in Path(job.relative_destination).parts[:-1]:
        current = current / part
        if not stat.S_ISDIR(current.lstat().st_mode):
            raise OptimizationWorkerError("Optimization destination contains an unsafe path component.")
    if destination.is_symlink():
        raise OptimizationWorkerError("Optimization destination cannot be a symlink.")
    return stage_real / f".{job.job_id}.candidate.mp4"


def _publish_qualified_candidate(index: MediaIndex, job: OptimizationJob | None, candidate: Path) -> None:
    if job is None or job.state != OptimizationJobState.qualified or not job.candidate_sha256:
        raise OptimizationWorkerError("Optimization candidate has no durable qualification evidence.")
    try:
        index.validate_optimization_source_authorization(job.job_id)
    except OptimizationAuthorizationError:
        _cleanup_staging(job)
        index.reject_optimization_authorization(job.job_id)
        return
    destination = job.destination_root.resolve(strict=True).joinpath(*Path(job.relative_destination).parts)
    if destination.exists():
        if destination.is_symlink() or not destination.is_file() or _sha256(destination) != job.candidate_sha256:
            raise OptimizationWorkerError("Optimization destination conflicts with the qualified output.")
    else:
        if not candidate.is_file() or candidate.is_symlink() or _sha256(candidate) != job.candidate_sha256:
            raise OptimizationWorkerError("Staged optimization output does not match its durable qualification hash.")
        try:
            os.link(candidate, destination, follow_symlinks=False)
        except FileExistsError:
            if destination.is_symlink() or not destination.is_file() or _sha256(destination) != job.candidate_sha256:
                raise OptimizationWorkerError("Optimization destination appeared with different content.")
        _fsync_directory(destination.parent)
    if _sha256(destination) != job.candidate_sha256:
        raise OptimizationWorkerError("Published optimization output failed content verification.")
    index.mark_optimization_published(job.job_id)
    _remove_regular_file(candidate)
    _fsync_directory(candidate.parent)


def _signature(path: Path, probe: dict[str, object]) -> MediaSignature:
    streams = probe["streams"]
    chapters = probe["chapters"]
    video = next(row for row in streams if row["codec_type"] == "video")

    def tracks(kind: str) -> tuple[TrackSignature, ...]:
        result = []
        for stream in streams:
            if stream["codec_type"] != kind:
                continue
            disposition = stream.get("disposition", {})
            result.append(TrackSignature(
                codec=stream["codec_name"],
                language=stream.get("tags", {}).get("language", ""),
                role=stream.get("tags", {}).get("title", ""),
                channels=stream.get("channels"),
                sample_rate=int(stream["sample_rate"]) if stream.get("sample_rate") else None,
                forced=bool(disposition.get("forced", 0)),
                hearing_impaired=bool(disposition.get("hearing_impaired", 0)),
            ))
        return tuple(result)

    return MediaSignature(
        size_bytes=path.stat().st_size, video_codec=video["codec_name"],
        width=video["width"], height=video["height"], pixel_format=video.get("pix_fmt", ""),
        color_primaries=video.get("color_primaries", ""),
        transfer_characteristics=video.get("color_transfer", ""),
        matrix_coefficients=video.get("color_space", ""),
        color_range=video.get("color_range", ""), frame_rate=video.get("avg_frame_rate", ""),
        duration_seconds=(
            float(probe.get("format", {}).get("duration"))
            if probe.get("format", {}).get("duration") is not None else None
        ),
        audio_tracks=tracks("audio"), subtitle_tracks=tracks("subtitle"),
        chapter_fingerprint=json.dumps(chapters, sort_keys=True, separators=(",", ":")),
    )


def _probe(
    ffprobe: str, path: Path, *, heartbeat: Callable[[], object] | None = None,
) -> dict[str, object]:
    result = _run([
        ffprobe, "-v", "error", "-show_streams", "-show_chapters",
        "-show_format", "-of", "json", str(path),
    ], heartbeat=heartbeat)
    try:
        payload = json.loads(result.stdout)
        streams = payload.get("streams")
        chapters = payload.get("chapters")
        if (
            not isinstance(streams, list)
            or any(not isinstance(stream, dict) or not isinstance(stream.get("codec_type"), str) for stream in streams)
            or not any(stream["codec_type"] == "video" for stream in streams)
            or not isinstance(chapters, list)
            or any(not isinstance(chapter, dict) for chapter in chapters)
            or not isinstance(payload.get("format"), dict)
        ):
            raise ValueError
        for stream in streams:
            kind = stream["codec_type"]
            if kind in {"video", "audio", "subtitle"}:
                if not isinstance(stream.get("codec_name"), str) or not stream["codec_name"]:
                    raise ValueError
                if not isinstance(stream.get("tags", {}), dict):
                    raise ValueError
                if not isinstance(stream.get("disposition", {}), dict):
                    raise ValueError
            if kind == "video" and (
                any(not isinstance(stream.get(key), int) or isinstance(stream.get(key), bool)
                    or stream[key] <= 0 for key in ("width", "height"))
            ):
                raise ValueError
        return payload
    except (ValueError, json.JSONDecodeError, AttributeError) as exc:
        raise OptimizationWorkerError("Media probe output is missing or malformed.") from exc


def _estimated_scratch_bytes(probe: dict[str, object]) -> int:
    """Estimate both uncompressed VMAF inputs from probed duration and frame rate."""
    streams = probe.get("streams")
    if not isinstance(streams, list):
        raise OptimizationWorkerError("Source duration, frame rate, or geometry is unknown for scratch-space planning.")
    video = next((row for row in streams if isinstance(row, dict) and row.get("codec_type") == "video"), None)
    format_info = probe.get("format", {})
    if video is None or not isinstance(format_info, dict):
        raise OptimizationWorkerError("Source duration, frame rate, or geometry is unknown for scratch-space planning.")
    try:
        duration = float(format_info.get("duration", video.get("duration", 0)))
        rate = float(Fraction(video.get("avg_frame_rate", "0/1")))
        width, height = video["width"], video["height"]
        if any(not isinstance(value, int) or isinstance(value, bool) for value in (width, height)):
            raise ValueError
    except (KeyError, TypeError, ValueError, ZeroDivisionError, OverflowError) as exc:
        raise OptimizationWorkerError(
            "Source duration, frame rate, or geometry is unknown for scratch-space planning."
        ) from exc
    if (
        not math.isfinite(duration) or not math.isfinite(rate)
        or duration <= 0 or rate <= 0 or width <= 0 or height <= 0
    ):
        raise OptimizationWorkerError("Source duration, frame rate, or geometry is unknown for scratch-space planning.")
    frame_count = duration * rate
    if not math.isfinite(frame_count):
        raise OptimizationWorkerError("Source duration, frame rate, or geometry is unknown for scratch-space planning.")
    frames = math.ceil(frame_count)
    bytes_per_frame = math.ceil(width * height * 3 / 2) + 128
    return frames * bytes_per_frame * 2


def _run(
    command: list[str], *, heartbeat: Callable[[], object] | None = None,
) -> subprocess.CompletedProcess[str]:
    process = subprocess.Popen(
        command, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    started = time.monotonic()
    next_heartbeat = started + 30
    try:
        while True:
            try:
                stdout, stderr = process.communicate(timeout=10)
                break
            except subprocess.TimeoutExpired:
                now = time.monotonic()
                if now - started >= 21_600:
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                    raise subprocess.TimeoutExpired(command, 21_600)
                if heartbeat is not None and now >= next_heartbeat:
                    try:
                        heartbeat()
                    except Exception:
                        process.terminate()
                        try:
                            process.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait()
                        raise
                    next_heartbeat = now + 30
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
    result = subprocess.CompletedProcess(command, process.returncode, stdout, stderr)
    if process.returncode:
        raise subprocess.CalledProcessError(
            process.returncode, command, output=stdout, stderr=stderr,
        )
    return result


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def _remove_regular_file(path: Path) -> None:
    try:
        info = path.lstat()
    except FileNotFoundError:
        return
    if not stat.S_ISREG(info.st_mode):
        raise OptimizationWorkerError("Optimization staging entry is not a regular file.")
    path.unlink()


def _cleanup_staging(job: OptimizationJob) -> None:
    candidate = job.staging_root / f".{job.job_id}.candidate.mp4"
    _remove_regular_file(candidate)
    prefix = f".ozma-vmaf-{job.job_id}-"
    for entry in job.staging_root.iterdir():
        if not entry.name.startswith(prefix):
            continue
        info = entry.lstat()
        if not stat.S_ISDIR(info.st_mode):
            raise OptimizationWorkerError("Optimization scratch entry is not a real directory.")
        shutil.rmtree(entry)
    _fsync_directory(job.staging_root)


def _fsync_directory(path: Path) -> None:
    descriptor = os.open(path, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0))
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--database", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--job-id", help="Run or resume one known job.")
    mode.add_argument("--cancel-job-id", help="Request cancellation of one job.")
    mode.add_argument("--batch", action="store_true", help="Run one bounded queue batch.")
    mode.add_argument("--watch", action="store_true", help="Poll and process bounded batches.")
    parser.add_argument(
        "--plan-policies", action="store_true",
        help="Refresh the configured viewer catalog and plan enabled optimization policies.",
    )
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--ffprobe", default="ffprobe")
    parser.add_argument("--vmaf", type=Path)
    parser.add_argument("--model", type=Path)
    parser.add_argument("--batch-size", type=int, default=4)
    parser.add_argument("--stale-after-seconds", type=int, default=900)
    parser.add_argument("--retry-failed-after-seconds", type=int, default=300)
    parser.add_argument("--poll-seconds", type=int, default=60)
    args = parser.parse_args()
    if args.plan_policies and args.cancel_job_id:
        parser.error("--plan-policies cannot be combined with --cancel-job-id")
    if args.watch and args.poll_seconds < 10:
        parser.error("--poll-seconds must be at least 10")
    if not 1 <= args.batch_size <= 100:
        parser.error("--batch-size must be between 1 and 100")
    if args.stale_after_seconds < 60 or args.retry_failed_after_seconds < 60:
        parser.error("retry and stale intervals must be at least 60 seconds")
    index = MediaIndex(args.database)
    if args.cancel_job_id:
        try:
            job = index.request_optimization_cancel(args.cancel_job_id)
        except CatalogError as exc:
            parser.error(str(exc))
        print(json.dumps({
            "job_id": job.job_id, "state": job.state.value,
            "cancel_requested": job.cancel_requested,
        }, sort_keys=True))
        return
    if args.plan_policies and args.job_id:
        parser.error("--plan-policies cannot be combined with --job-id")
    if args.vmaf is None or args.model is None:
        parser.error("--vmaf and --model are required for optimization work")
    ffmpeg = shutil.which(args.ffmpeg)
    ffprobe = shutil.which(args.ffprobe)
    if ffmpeg is None or ffprobe is None:
        parser.error("--ffmpeg and --ffprobe must identify installed executables")
    if args.job_id:
        try:
            job = run_optimization_job(
                index, args.job_id, ffmpeg=ffmpeg, ffprobe=ffprobe,
                vmaf=args.vmaf, model=args.model,
                recover_stale_after_seconds=args.stale_after_seconds,
            )
        except OptimizationAuthorizationError:
            job = index.reject_optimization_authorization(args.job_id)
        except (OptimizationWorkerError, CatalogError) as exc:
            parser.error(str(exc))
        print(json.dumps({
            "job_id": job.job_id, "state": job.state.value,
            "attempts": job.attempts, "assessment": job.assessment,
            "candidate_sha256": job.candidate_sha256,
        }, sort_keys=True))
        return
    if args.plan_policies:
        from .media_catalog_runtime import configured_runtime, plan_enabled_optimizations

        runtime = configured_runtime()
        if runtime is None or runtime[1] is None:
            parser.error("--plan-policies requires the configured Jellyfin catalog runtime")
        runtime_index, adapter, principal_scope, _principal_user_id = runtime
        if runtime_index.path.resolve() != index.path.resolve():
            parser.error("--plan-policies requires --database to match OZMA_MEDIA_INDEX_PATH")

        async def plan_once() -> int:
            jobs = await plan_enabled_optimizations(
                index, adapter, principal_scope=principal_scope,
            )
            return len(jobs)

        if not args.watch:
            planned = asyncio.run(plan_once())
            report = run_optimization_batch(
                index, ffmpeg=ffmpeg, ffprobe=ffprobe, vmaf=args.vmaf, model=args.model,
                batch_size=args.batch_size, stale_after_seconds=args.stale_after_seconds,
                retry_failed_after_seconds=args.retry_failed_after_seconds,
            )
            print(json.dumps({
                "at": datetime.now(timezone.utc).isoformat(), "planned": planned,
                "execution": report,
            }, sort_keys=True), flush=True)
            return
    while True:
        planned = asyncio.run(plan_once()) if args.plan_policies else 0
        report = run_optimization_batch(
            index, ffmpeg=ffmpeg, ffprobe=ffprobe, vmaf=args.vmaf, model=args.model,
            batch_size=args.batch_size, stale_after_seconds=args.stale_after_seconds,
            retry_failed_after_seconds=args.retry_failed_after_seconds,
        )
        print(json.dumps({
            "at": datetime.now(timezone.utc).isoformat(), "planned": planned, **report,
        }, sort_keys=True), flush=True)
        if not args.watch:
            return
        time.sleep(args.poll_seconds)


if __name__ == "__main__":
    main()
