# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Bounded, single-process asynchronous HLS VOD preparation jobs.

``POST /api/v1/media/offers/{offer_id}/hls`` retains its existing synchronous
default.  A caller that explicitly sends ``Prefer: respond-async`` receives an
opaque job identity instead, and polls ``/api/v1/media/hls-jobs/{job_id}``.

Design boundaries and limitations
---------------------------------
* Jobs are process-local, in-memory, and bounded by queue size, retained job
  count, TTL, and a fixed maximum number of concurrent FFmpeg preparations.
  Blocking open/verify/encode work runs on a dedicated queue executor capped at
  the same parallelism, so a cancelled task whose encoder thread is still
  finishing cannot overlap a replacement encoder beyond the configured bound.
  A process restart, worker cancellation, or shutdown loses all job state and
  old status URLs fail closed (404).  Interrupted encodes are never resumed or
  automatically replayed.  Durable HLS session records are still subject to
  their existing cleanup rules.
* Identical live requests from the same viewer for the same offer, source
  revision, grant, and selected audio/subtitle streams share one job.  A ready
  job also reuses an existing durable HLS session instead of encoding again.
  Failed jobs are retained briefly for sanitized status reads but do not block
  a later retry.
* Job entries retain only scoped viewer/offer/grant identifiers, the immutable
  offer snapshot, stream indices, hashes, validated private root paths, and
  encoder settings.  Request objects, headers, JWTs, provider API keys, and
  live provider adapters are never stored in a job.  The worker reads the
  current runtime by reference and fails closed if the runtime identity or
  bound principal changed after submission.
* The worker validates storage roots again, rechecks the exact offer/grant
  before reserving, before publishing, and on every status read.  A revoked or
  expired grant, changed offer revision, or stale catalog record denies the
  status request instead of returning a job result.
* Any failure or cancellation after reservation discards the durable session
  row and removes its package and staging directory.  Failure details are
  fixed sanitized messages; raw exceptions, provider paths, tokens, and encoder
  diagnostics are not retained in jobs or returned to clients.
* Existing HLS session expiry is unchanged: a resumed/new session expires at
  its durable ``expires_at`` (at most two hours, capped by the grant lifetime)
  and startup/request cleanup removes expired sessions and packages.  A ready
  job returns the existing HLS success response (HTTP 200) only while that
  exact session is still live; an expired or closed session yields a sanitized
  failure/expiry response rather than stale URLs.  Synchronous HLS creation
  and direct HLS asset serving are unchanged.
* The Jellyfin compatibility ``PlaybackInfo`` route remains synchronous in
  its own controller module; this module changes only the native media API
  routes and their startup/shutdown wiring.
"""

from __future__ import annotations

import asyncio
from concurrent.futures import ThreadPoolExecutor
from contextvars import ContextVar
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
import logging
import os
from pathlib import Path
import re
import secrets
import sqlite3
import threading
import time
from typing import Any, Awaitable, Callable
from urllib.parse import quote

log = logging.getLogger(__name__)

DEFAULT_MAX_PARALLELISM = 1
DEFAULT_MAX_PENDING = 16
DEFAULT_MAX_JOBS = 64
DEFAULT_TTL_SECONDS = 30 * 60.0

_JOB_ID_PATTERN = re.compile(r"[A-Za-z0-9_-]{16,128}")

if __package__:
    from . import media_delivery, media_hls, media_index, media_library
    from .delivery_offers import DeliveryOffer
else:  # pragma: no cover - standalone import path used by some scripts
    import media_delivery, media_hls, media_index, media_library
    from delivery_offers import DeliveryOffer

_JOB_EXECUTOR: ContextVar[ThreadPoolExecutor | None] = ContextVar(
    "media_hls_job_executor", default=None,
)
_JOB_BLOCKING_SLOTS: ContextVar[threading.BoundedSemaphore | None] = ContextVar(
    "media_hls_job_blocking_slots", default=None,
)


async def _run_job_blocking(operation: Callable[[], Any]) -> Any:
    """Run bounded blocking work on the queue's capped executor when present."""
    executor = _JOB_EXECUTOR.get()
    slots = _JOB_BLOCKING_SLOTS.get()

    def gated() -> Any:
        if slots is None:
            return operation()
        with slots:
            return operation()

    if executor is not None:
        return await asyncio.get_running_loop().run_in_executor(executor, gated)
    if slots is not None:
        return await asyncio.to_thread(gated)
    return await asyncio.to_thread(operation)


class HlsJobFailure(RuntimeError):
    """A sanitized failure status that may be returned to the job owner."""

    def __init__(self, status_code: int, detail: str) -> None:
        super().__init__(detail)
        self.status_code = int(status_code)
        self.detail = detail


class HlsQueueFull(HlsJobFailure):
    """The bounded pending/running queue or retained job table is full."""

    def __init__(self) -> None:
        super().__init__(429, "HLS preparation queue is full")


@dataclass
class HlsJob:
    """In-memory job metadata. Never contains a Request or auth secret."""

    job_id: str
    dedup_key: tuple[Any, ...]
    principal_scope: str
    principal_user_id: str
    offer_id: str
    grant_id: str
    offer: DeliveryOffer
    source_revision: str
    source_sha256: str
    destination_path_sha256: str
    audio_stream_index: int | None
    subtitle_stream_index: int | None
    source_roots: tuple[Path, ...]
    hls_root: Path
    video_encoder: str
    gpu_index: int | None
    runtime_index_id: int
    runtime_adapter_id: int
    created_at: float
    expires_at: float
    state: str = "pending"
    result: dict[str, Any] | None = None
    session_id: str | None = None
    failure_status: int | None = None
    failure_detail: str | None = None
    started_at: float | None = None
    finished_at: float | None = None


def hls_session_payload(session: Any, variants: Any) -> dict[str, Any]:
    """Build the existing HLS session success response body."""
    return {
        "session_id": session.session_id,
        "master_url": f"/api/v1/media/hls/{session.session_id}/master.m3u8",
        "expires_at": session.expires_at.isoformat(),
        "source_revision": session.source_revision,
        "audio_stream_index": session.audio_stream_index,
        "audio_language": session.audio_language,
        "subtitle_stream_index": session.subtitle_stream_index,
        "subtitle_language": session.subtitle_language,
        "subtitle_kind": session.subtitle_kind,
        "variants": [{
            "name": variant.name,
            "height": variant.target_height,
            "video_bitrate": variant.video_bitrate,
            "audio_bitrate": variant.audio_bitrate,
            "playlist_url": (
                f"/api/v1/media/hls/{session.session_id}/"
                f"{quote(variant.name, safe='')}/index.m3u8"
            ),
            "segment_count": variant.segment_count,
        } for variant in variants],
    }


class HlsJobQueue:
    """Bounded in-process queue with deduplication and fail-closed lifecycle."""

    def __init__(
        self,
        handler: Callable[[HlsJob], Awaitable[dict[str, Any]]],
        *,
        max_parallelism: int = DEFAULT_MAX_PARALLELISM,
        max_pending: int = DEFAULT_MAX_PENDING,
        max_jobs: int = DEFAULT_MAX_JOBS,
        ttl_seconds: float = DEFAULT_TTL_SECONDS,
        clock: Callable[[], float] | None = None,
    ) -> None:
        if (
            isinstance(max_parallelism, bool) or not isinstance(max_parallelism, int)
            or max_parallelism < 1 or max_parallelism > 8
        ):
            raise ValueError("HLS job max parallelism must be from 1 to 8.")
        if (
            isinstance(max_pending, bool) or not isinstance(max_pending, int)
            or max_pending < max_parallelism or max_pending > 128
        ):
            raise ValueError("HLS job pending bound is invalid.")
        if (
            isinstance(max_jobs, bool) or not isinstance(max_jobs, int)
            or max_jobs < max_pending or max_jobs > 512
        ):
            raise ValueError("HLS job retention bound is invalid.")
        if not isinstance(ttl_seconds, (int, float)) or isinstance(ttl_seconds, bool) or not 0 < ttl_seconds <= 86_400:
            raise ValueError("HLS job TTL must be positive and at most one day.")
        self._handler = handler
        self.max_parallelism = max_parallelism
        self.max_pending = max_pending
        self.max_jobs = max_jobs
        self.ttl_seconds = float(ttl_seconds)
        self._clock = clock
        self._jobs: dict[str, HlsJob] = {}
        self._dedup: dict[tuple[Any, ...], str] = {}
        self._queue: asyncio.Queue[str] = asyncio.Queue()
        self._workers: list[asyncio.Task[None]] = []
        self._running_tasks: dict[str, asyncio.Task[Any]] = {}
        self._executor: ThreadPoolExecutor | None = None
        self._blocking_slots = threading.BoundedSemaphore(max_parallelism)
        self._stopping = False
        self._idle_purge_interval = min(5.0, max(0.01, self.ttl_seconds / 2))

    def _now(self) -> float:
        return self._clock() if self._clock is not None else time.monotonic()

    def purge_expired(self, *, at: float | None = None) -> int:
        """Remove expired jobs and cancel an encode that outlived its TTL."""
        now = self._now() if at is None else at
        removed = 0
        current = None
        try:
            current = asyncio.current_task()
        except RuntimeError:
            current = None
        for job in list(self._jobs.values()):
            if job.expires_at <= now:
                task = self._running_tasks.get(job.job_id)
                self._remove_job(job)
                removed += 1
                if task is not None and task is not current:
                    task.cancel()
        return removed

    def _remove_job(self, job: HlsJob) -> None:
        self._jobs.pop(job.job_id, None)
        if self._dedup.get(job.dedup_key) == job.job_id:
            self._dedup.pop(job.dedup_key, None)

    async def submit(
        self,
        *,
        offer: DeliveryOffer,
        principal_scope: str,
        principal_user_id: str,
        grant_id: str,
        audio_stream_index: int | None,
        subtitle_stream_index: int | None,
        source_roots: tuple[Path, ...],
        hls_root: Path,
        video_encoder: str,
        gpu_index: int | None,
        runtime_index_id: int,
        runtime_adapter_id: int,
        is_ready_valid: Callable[[HlsJob], bool] | None = None,
    ) -> HlsJob:
        """Enqueue one authenticated preparation request or return a dedup match."""
        if self._stopping:
            raise HlsJobFailure(503, "HLS preparation queue is unavailable")
        evidence = offer.verified_readiness_evidence
        if (
            evidence is None or not evidence.content_sha256
            or not evidence.destination_path_sha256
            or offer.principal_scope != principal_scope
        ):
            raise ValueError("HLS job requires a verified scoped offer.")
        now = self._now()
        self.purge_expired(at=now)
        dedup_key = (
            principal_scope, principal_user_id, offer.offer_id,
            offer.source_revision, evidence.content_sha256, grant_id,
            audio_stream_index, subtitle_stream_index, str(hls_root),
            video_encoder, gpu_index, runtime_index_id, runtime_adapter_id,
        )
        existing_id = self._dedup.get(dedup_key)
        if existing_id is not None:
            existing = self._jobs.get(existing_id)
            if existing is not None and existing.state in {"pending", "running", "ready"}:
                if (
                    existing.state == "ready" and is_ready_valid is not None
                    and not is_ready_valid(existing)
                ):
                    self.invalidate(
                        existing, status_code=410,
                        detail="HLS playback session is no longer available",
                    )
                else:
                    return existing
            if self._dedup.get(dedup_key) == existing_id:
                self._dedup.pop(dedup_key, None)
        pending_or_running = sum(
            job.state in {"pending", "running"} for job in self._jobs.values()
        )
        if pending_or_running >= self.max_pending or len(self._jobs) >= self.max_jobs:
            raise HlsQueueFull()
        job_id = secrets.token_urlsafe(24)
        while job_id in self._jobs:
            job_id = secrets.token_urlsafe(24)
        job = HlsJob(
            job_id=job_id,
            dedup_key=dedup_key,
            principal_scope=principal_scope,
            principal_user_id=principal_user_id,
            offer_id=offer.offer_id,
            grant_id=grant_id,
            offer=offer,
            source_revision=offer.source_revision,
            source_sha256=evidence.content_sha256,
            destination_path_sha256=evidence.destination_path_sha256,
            audio_stream_index=audio_stream_index,
            subtitle_stream_index=subtitle_stream_index,
            source_roots=tuple(Path(root) for root in source_roots),
            hls_root=Path(hls_root),
            video_encoder=video_encoder,
            gpu_index=gpu_index,
            runtime_index_id=runtime_index_id,
            runtime_adapter_id=runtime_adapter_id,
            created_at=now,
            expires_at=now + self.ttl_seconds,
        )
        self._jobs[job_id] = job
        self._dedup[dedup_key] = job_id
        self._queue.put_nowait(job_id)
        try:
            await self.start()
        except BaseException:
            self._remove_job(job)
            raise
        return job

    async def start(self) -> None:
        """Start (or replenish) the fixed number of worker coroutines."""
        if self._stopping:
            if any(not task.done() for task in self._workers):
                raise HlsJobFailure(503, "HLS preparation queue is unavailable")
            # A completed shutdown leaves no jobs; an explicit app restart may
            # start a fresh empty queue (old status URLs remain 404).
            self._stopping = False
            self._queue = asyncio.Queue()
        if self._executor is None:
            self._executor = ThreadPoolExecutor(
                max_workers=self.max_parallelism,
                thread_name_prefix="media-hls-job",
            )
        self._ensure_workers()

    def _ensure_workers(self) -> None:
        self._workers = [task for task in self._workers if not task.done()]
        while len(self._workers) < self.max_parallelism:
            task = asyncio.create_task(
                self._worker_loop(), name=f"media-hls-job-worker-{len(self._workers) + 1}",
            )
            self._workers.append(task)
            task.add_done_callback(self._worker_done)

    def _worker_done(self, task: asyncio.Task[None]) -> None:
        try:
            self._workers.remove(task)
        except ValueError:
            pass
        if self._stopping:
            return
        if task.cancelled():
            log.warning("HLS preparation worker was cancelled; replacing it")
        else:
            try:
                error = task.exception()
            except asyncio.CancelledError:
                return
            if error is not None:
                log.warning("HLS preparation worker stopped: %s", type(error).__name__)
        try:
            self._ensure_workers()
        except RuntimeError:
            # The event loop is already closed; a restarted app starts fresh.
            pass

    async def _worker_loop(self) -> None:
        while not self._stopping:
            try:
                job_id = await asyncio.wait_for(
                    self._queue.get(), timeout=self._idle_purge_interval,
                )
            except TimeoutError:
                self.purge_expired()
                continue
            except asyncio.CancelledError:
                raise
            try:
                self.purge_expired()
                job = self._jobs.get(job_id)
                if job is None or job.state != "pending":
                    continue
                if job.expires_at <= self._now():
                    self._remove_job(job)
                    continue
                job.state = "running"
                job.started_at = self._now()
                self._running_tasks[job.job_id] = asyncio.current_task()  # type: ignore[assignment]
                executor_token = _JOB_EXECUTOR.set(self._executor)
                slots_token = _JOB_BLOCKING_SLOTS.set(self._blocking_slots)
                try:
                    result = await self._handler(job)
                except asyncio.CancelledError:
                    self._mark_failed(job, 503, "HLS preparation was cancelled")
                    raise
                except HlsJobFailure as exc:
                    self._mark_failed(job, exc.status_code, exc.detail)
                except Exception as exc:  # pragma: no cover - defensive sanitization
                    log.warning("HLS preparation job %s failed: %s", job.job_id[:8], type(exc).__name__)
                    self._mark_failed(job, 503, "HLS package could not be safely prepared")
                else:
                    self._mark_ready(job, result)
                finally:
                    _JOB_BLOCKING_SLOTS.reset(slots_token)
                    _JOB_EXECUTOR.reset(executor_token)
                    self._running_tasks.pop(job.job_id, None)
            finally:
                self._queue.task_done()

    def _mark_ready(self, job: HlsJob, result: dict[str, Any]) -> None:
        now = self._now()
        job.state = "ready"
        job.result = dict(result)
        job.session_id = result.get("session_id")
        job.failure_status = None
        job.failure_detail = None
        job.finished_at = now
        job.expires_at = now + self.ttl_seconds

    def _mark_failed(self, job: HlsJob, status_code: int, detail: str) -> None:
        now = self._now()
        job.state = "failed"
        job.result = None
        job.session_id = None
        job.failure_status = int(status_code)
        job.failure_detail = detail
        job.finished_at = now
        job.expires_at = now + self.ttl_seconds
        if self._dedup.get(job.dedup_key) == job.job_id:
            self._dedup.pop(job.dedup_key, None)

    def get(
        self,
        job_id: str,
        *,
        principal_scope: str,
        principal_user_id: str,
        at: float | None = None,
    ) -> HlsJob | None:
        """Read one job only for its exact bound viewer; expired jobs are removed."""
        if not isinstance(job_id, str) or not _JOB_ID_PATTERN.fullmatch(job_id):
            return None
        now = self._now() if at is None else at
        self.purge_expired(at=now)
        job = self._jobs.get(job_id)
        if (
            job is None or job.principal_scope != principal_scope
            or job.principal_user_id != principal_user_id
        ):
            return None
        if job.state != "running" and job.expires_at <= now:
            self._remove_job(job)
            return None
        return job

    def invalidate(self, job: HlsJob, *, status_code: int = 410,
                   detail: str = "HLS playback session is no longer available") -> None:
        """Drop a stale ready result so a later submission can prepare again."""
        if job.state == "ready":
            self._mark_failed(job, status_code, detail)

    async def shutdown(self) -> None:
        """Stop workers and clear all process-local job state (fail closed)."""
        self._stopping = True
        tasks = list(self._workers)
        for task in tasks:
            task.cancel()
        if tasks:
            await asyncio.gather(*tasks, return_exceptions=True)
        self._workers.clear()
        self._running_tasks.clear()
        while not self._queue.empty():
            try:
                self._queue.get_nowait()
                self._queue.task_done()
            except asyncio.QueueEmpty:
                break
        self._jobs.clear()
        self._dedup.clear()
        self._queue = asyncio.Queue()
        executor = self._executor
        self._executor = None
        if executor is not None:
            executor.shutdown(wait=False, cancel_futures=True)


def _cleanup_failed_reservation(
    index: Any, hls_root: Path, session_id: str, package: Any,
) -> None:
    path = None
    try:
        path = index.discard_hls_session(session_id)
    except Exception:
        path = None
    cleanup_target = package.root if package is not None else path
    if cleanup_target is None:
        return
    try:
        media_hls.remove_hls_package(hls_root, cleanup_target)
    except (OSError, ValueError, media_hls.HlsPackagingError):
        pass


def _map_packaging_failure(exc: BaseException, gpu_index: int | None) -> HlsJobFailure:
    if isinstance(exc, HlsJobFailure):
        return exc
    if isinstance(exc, media_hls.HlsPackagingError):
        message = str(exc)
        if "Selected HLS audio stream is unavailable" in message:
            return HlsJobFailure(422, "Selected audio track is unavailable")
        if "Selected HLS subtitle" in message:
            return HlsJobFailure(422, "Selected subtitle track is unavailable or unsupported")
        if "subtitle burn-in requires" in message:
            return HlsJobFailure(422, "Subtitle burn-in is unavailable for this video format")
        if exc.code == "NVENC_UNAVAILABLE":
            return HlsJobFailure(
                503,
                f"NVIDIA HLS encoding could not initialize on GPU {gpu_index}; "
                "GPU memory or driver resources may be unavailable.",
            )
    return HlsJobFailure(503, "HLS package could not be safely prepared")


def _session_matches_job(session: Any, job: HlsJob, now: datetime) -> bool:
    return bool(
        session is not None
        and session.offer == job.offer
        and session.grant_id == job.grant_id
        and session.source_revision == job.source_revision
        and session.source_sha256 == job.source_sha256
        and (
            job.audio_stream_index is None
            or session.audio_stream_index == job.audio_stream_index
        )
        and session.subtitle_stream_index == job.subtitle_stream_index
        and session.expires_at > now
        and session.package_root.parent == job.hls_root
        and session.package_root.name == session.session_id
    )


def hls_job_session_is_live(
    index: Any, job: HlsJob, *, at: datetime | None = None,
) -> bool:
    """True only while a ready job still names a live matching HLS session."""
    if job.state != "ready" or not job.session_id or job.result is None:
        return False
    now = at or datetime.now(timezone.utc)
    try:
        session = index.get_hls_session(job.session_id, job.principal_scope, at=now)
    except (media_index.CatalogError, OSError, sqlite3.Error, ValueError):
        return False
    return _session_matches_job(session, job, now)


async def prepare_hls_package(
    index: Any,
    adapter: Any,
    *,
    principal_scope: str,
    offer_id: str,
    grant_id: str,
    offer: DeliveryOffer,
    source_revision: str,
    source_sha256: str,
    destination_path_sha256: str,
    audio_stream_index: int | None,
    subtitle_stream_index: int | None,
    source_roots: tuple[Path, ...],
    hls_root: Path,
    video_encoder: str,
    gpu_index: int | None,
    expires_at: datetime,
    now: datetime,
) -> tuple[dict[str, Any], bool]:
    """Shared sync/async HLS session preparation with existing response semantics.

    Returns ``(existing_hls_session_payload, reused)``.
    """
    media_hls.cleanup_expired_hls_packages(index, hls_root, at=now)

    try:
        reusable = index.find_reusable_hls_session(
            principal_scope, offer_id, grant_id,
            audio_stream_index, subtitle_stream_index, at=now,
        )
    except (media_index.CatalogError, OSError, sqlite3.Error, ValueError):
        reusable = None
    if reusable is not None:
        package = None
        try:
            package = reusable.package_root.resolve(strict=True)
            if (
                reusable.offer != offer
                or reusable.source_revision != source_revision
                or reusable.source_sha256 != source_sha256
                or package.parent != hls_root or package.name != reusable.session_id
            ):
                raise media_hls.HlsPackagingError(
                    "Reusable HLS session does not match the current offer.",
                )
            variants = media_hls.inspect_published_hls_vod(
                package, expected_total_bytes=reusable.total_bytes,
            )
            if not index.offer_grant_is_active(
                principal_scope, offer_id, grant_id,
                expected_offer=offer, at=now,
            ):
                raise HlsJobFailure(404, "HLS playback grant is no longer active")
            return hls_session_payload(reusable, variants), True
        except HlsJobFailure:
            raise
        except (
            media_index.CatalogError, OSError, ValueError,
            media_hls.HlsPackagingError,
        ):
            stale_root = index.discard_hls_session(
                reusable.session_id, principal_scope=principal_scope,
            )
            if stale_root is not None:
                try:
                    if stale_root.parent.resolve(strict=True) == hls_root:
                        media_hls.remove_hls_package(hls_root, stale_root)
                except (OSError, ValueError, media_hls.HlsPackagingError):
                    pass

    session_id = secrets.token_hex(16)
    package_root = hls_root / session_id
    try:
        index.reserve_hls_session(
            session_id, principal_scope, offer_id, grant_id, package_root,
            expires_at=expires_at, reserved_bytes=8 * 1024**3, at=now,
            maximum_scope_sessions=2, maximum_global_sessions=4,
        )
    except media_index.CatalogError:
        raise HlsJobFailure(
            409, "HLS session capacity or authorization is unavailable",
        ) from None
    except (OSError, sqlite3.Error, ValueError):
        raise HlsJobFailure(503, "HLS package could not be safely prepared") from None

    package = None
    encode_cancelled = threading.Event()

    def _check_cancelled() -> None:
        task = asyncio.current_task()
        if task is not None and task.cancelling():
            encode_cancelled.set()
            raise asyncio.CancelledError

    def _verify_source() -> None:
        if encode_cancelled.is_set():
            raise media_hls.HlsPackagingError("HLS package preparation was cancelled.")
        fd = None
        try:
            fd, _size, _digest, _identity = media_delivery.open_verified_media_file(
                media_path,
                expected_sha256=source_sha256,
                expected_path_sha256=destination_path_sha256,
            )
        finally:
            if fd is not None:
                os.close(fd)

    def _encode() -> Any:
        if encode_cancelled.is_set():
            raise media_hls.HlsPackagingError("HLS package preparation was cancelled.")
        prepared = media_hls.package_hls_vod(
            media_path,
            expected_source_sha256=source_sha256,
            source_revision=source_revision, staging_root=hls_root,
            maximum_output_bytes=8 * 1024**3, minimum_free_bytes=512 * 1024**2,
            package_id=session_id, audio_stream_index=audio_stream_index,
            subtitle_stream_index=subtitle_stream_index,
            video_encoder=video_encoder, gpu_index=gpu_index,
        )
        if encode_cancelled.is_set():
            try:
                media_hls.remove_hls_package(hls_root, prepared.root)
            except (OSError, ValueError, media_hls.HlsPackagingError):
                pass
            raise media_hls.HlsPackagingError("HLS package preparation was cancelled.")
        return prepared

    try:
        if offer.provider == "ozma-local":
            media_path = media_library.resolve_registered_local_path(
                index, principal_scope, offer.provider_item_id, source_roots,
            )
        else:
            media_path = index.resolve_migration_adoption_path(
                principal_scope, offer.provider, offer.provider_item_id,
                allowed_roots=source_roots,
            )
            if media_path is None:
                if adapter is None:
                    raise ValueError("Registered media path is unavailable")
                media_path = await adapter.resolve_local_item_path(
                    item_id=offer.provider_item_id, allowed_roots=source_roots,
                )
        if media_path is None:
            raise ValueError("Registered media path is unavailable")
        await _run_job_blocking(_verify_source)
        _check_cancelled()
        package = await _run_job_blocking(_encode)
        _check_cancelled()
        if not index.offer_grant_is_active(
            principal_scope, offer_id, grant_id,
            expected_offer=offer,
        ):
            raise media_index.CatalogError(
                "HLS offer authorization changed while encoding.",
            )
        session = index.publish_hls_session(
            session_id, total_bytes=package.total_bytes,
            audio_stream_index=package.audio_stream_index,
            audio_language=package.audio_language,
            subtitle_stream_index=package.subtitle_stream_index,
            subtitle_language=package.subtitle_language,
            subtitle_kind=package.subtitle_kind,
        )
    except BaseException as exc:
        if isinstance(exc, asyncio.CancelledError):
            encode_cancelled.set()
        _cleanup_failed_reservation(index, hls_root, session_id, package)
        if isinstance(exc, (asyncio.CancelledError, KeyboardInterrupt, SystemExit)):
            raise
        mapped = _map_packaging_failure(exc, gpu_index)
        if mapped is exc:
            raise
        raise mapped from None
    return hls_session_payload(session, package.variants), False


async def run_hls_job(app_state: Any, job: HlsJob) -> dict[str, Any]:
    """Execute one job using the current runtime and exact offer/grant."""
    runtime = getattr(app_state, "media_catalog_runtime", None)
    if runtime is None:
        raise HlsJobFailure(503, "HLS media delivery is not configured")
    try:
        index, adapter, principal_scope, principal_user_id = runtime
    except (TypeError, ValueError):
        raise HlsJobFailure(503, "HLS media delivery is not configured") from None
    if (
        principal_scope != job.principal_scope or principal_user_id != job.principal_user_id
        or id(index) != job.runtime_index_id or id(adapter) != job.runtime_adapter_id
    ):
        raise HlsJobFailure(404, "HLS preparation authorization is unavailable")
    try:
        roots = media_delivery.configured_source_roots()
        hls_root = media_hls.configured_hls_root()
        video_encoder, gpu_index = media_hls.configured_hls_video_encoder()
    except ValueError:
        raise HlsJobFailure(
            503, "HLS source and storage roots are not configured safely",
        ) from None
    if (
        not roots or hls_root is None or tuple(roots) != job.source_roots
        or hls_root != job.hls_root or video_encoder != job.video_encoder
        or gpu_index != job.gpu_index
    ):
        raise HlsJobFailure(503, "HLS preparation configuration changed")

    now = datetime.now(timezone.utc)
    try:
        active = index.offer_grant_is_active(
            principal_scope, job.offer_id, job.grant_id,
            expected_offer=job.offer, at=now,
        )
    except (media_index.CatalogError, OSError, sqlite3.Error, ValueError):
        raise HlsJobFailure(503, "HLS offer authorization is unavailable") from None
    if not active:
        raise HlsJobFailure(404, "HLS playback grant is no longer active")
    try:
        grant = index.get_offer_grant(principal_scope, job.grant_id, job.offer_id)
    except (media_index.CatalogError, OSError, sqlite3.Error, ValueError):
        raise HlsJobFailure(503, "HLS offer authorization is unavailable") from None
    if grant is None or not grant.allows_playback(job.offer, principal_scope, now):
        raise HlsJobFailure(404, "HLS playback grant is no longer active")
    expires_at = now + timedelta(hours=2)
    if grant.valid_until is not None:
        expires_at = min(expires_at, grant.valid_until)
    if expires_at <= now:
        raise HlsJobFailure(404, "Media playback grant has expired")

    payload, _reused = await prepare_hls_package(
        index, adapter,
        principal_scope=principal_scope, offer_id=job.offer_id, grant_id=job.grant_id,
        offer=job.offer, source_revision=job.source_revision,
        source_sha256=job.source_sha256,
        destination_path_sha256=job.destination_path_sha256,
        audio_stream_index=job.audio_stream_index,
        subtitle_stream_index=job.subtitle_stream_index,
        source_roots=job.source_roots, hls_root=hls_root,
        video_encoder=video_encoder, gpu_index=gpu_index,
        expires_at=expires_at, now=now,
    )
    return payload


def make_hls_job_handler(app_state: Any) -> Callable[[HlsJob], Awaitable[dict[str, Any]]]:
    """Bind a handler to app state without capturing any Request object."""

    async def handler(job: HlsJob) -> dict[str, Any]:
        return await run_hls_job(app_state, job)

    return handler
