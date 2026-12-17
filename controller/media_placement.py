# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Restart-safe staged copies for verified media placement."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timezone
from enum import StrEnum
import fcntl
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat

if __package__:
    from .delivery_offers import DeliveryOffer, OfferEvidence, OfferReadiness
    from .media_identity import project_media_identity
else:
    from delivery_offers import DeliveryOffer, OfferEvidence, OfferReadiness
    from media_identity import project_media_identity


class PlacementError(RuntimeError):
    """A media copy could not be safely staged, verified, or published."""


class PlacementAuthorizationError(PlacementError):
    """The persisted source offer or grant no longer authorizes a copy."""


@dataclass(frozen=True)
class PlacementPolicy:
    """Durable viewer-scoped desired state for one managed working set."""

    policy_id: str
    principal_scope: str
    destination_root: Path
    staging_root: Path
    selected_series_provider_item_id: str
    pinned_movie_work_ids: frozenset[str]
    max_height: int = 1080
    required_audio_track_ids: frozenset[str] = frozenset()
    required_subtitle_track_ids: frozenset[str] = frozenset()
    max_bytes_per_item: int = 100_000_000_000
    minimum_free_bytes: int = 0
    enabled: bool = True
    evict_out_of_policy: bool = False

    def __post_init__(self) -> None:
        if not re.fullmatch(r"[A-Za-z0-9._-]{1,128}", self.policy_id) or self.policy_id in {".", ".."}:
            raise ValueError("Placement policy ID is invalid.")
        if not self.principal_scope.strip() or not self.selected_series_provider_item_id.strip():
            raise ValueError("Placement policy requires a viewer scope and selected series.")
        if not self.destination_root.is_absolute() or not self.staging_root.is_absolute():
            raise ValueError("Placement policy roots must be absolute paths.")
        if self.max_height <= 0 or self.max_bytes_per_item <= 0 or self.minimum_free_bytes < 0:
            raise ValueError("Placement policy resource limits are invalid.")
        if any(not value.strip() for value in (
            *self.pinned_movie_work_ids,
            *self.required_audio_track_ids,
            *self.required_subtitle_track_ids,
        )):
            raise ValueError("Placement policy identities and track IDs cannot be empty.")

    def to_dict(self) -> dict[str, object]:
        return {
            "policy_id": self.policy_id,
            "principal_scope": self.principal_scope,
            "destination_root": str(self.destination_root),
            "staging_root": str(self.staging_root),
            "selected_series_provider_item_id": self.selected_series_provider_item_id,
            "pinned_movie_work_ids": sorted(self.pinned_movie_work_ids),
            "max_height": self.max_height,
            "required_audio_track_ids": sorted(self.required_audio_track_ids),
            "required_subtitle_track_ids": sorted(self.required_subtitle_track_ids),
            "max_bytes_per_item": self.max_bytes_per_item,
            "minimum_free_bytes": self.minimum_free_bytes,
            "enabled": self.enabled,
            "evict_out_of_policy": self.evict_out_of_policy,
        }

    @classmethod
    def from_dict(cls, payload: dict[str, object]) -> PlacementPolicy:
        data = dict(payload)
        data["destination_root"] = Path(str(data["destination_root"]))
        data["staging_root"] = Path(str(data["staging_root"]))
        data.setdefault("enabled", True)
        data.setdefault("evict_out_of_policy", False)
        for name in ("pinned_movie_work_ids", "required_audio_track_ids", "required_subtitle_track_ids"):
            data[name] = frozenset(data.get(name) or ())
        return cls(**data)


@dataclass(frozen=True)
class WorkingSetTarget:
    """A fresh catalog edition and ready offer selected by placement policy."""

    reason: str
    catalog_item: dict[str, object]
    offer: DeliveryOffer


def select_working_set_targets(
    catalog_items: list[dict[str, object]],
    offers: list[DeliveryOffer],
    *,
    principal_scope: str,
    pinned_movie_work_ids: set[str],
    selected_series_provider_item_id: str,
    snapshot_complete: bool,
    max_height: int = 1080,
    required_audio_track_ids: frozenset[str] = frozenset(),
    required_subtitle_track_ids: frozenset[str] = frozenset(),
) -> tuple[WorkingSetTarget, ...]:
    """Select ready, scoped movie pins and the latest two numbered episodes.

    An incomplete snapshot or an unresolvable episode ordering yields no
    partial target list. Catalog rows must come from one complete browse
    snapshot; this function does not perform provider I/O or schedule copies.
    """
    if max_height <= 0:
        raise ValueError("Working-set maximum height must be positive.")
    selected = select_working_set_catalog_items(
        catalog_items, principal_scope=principal_scope,
        pinned_movie_work_ids=pinned_movie_work_ids,
        selected_series_provider_item_id=selected_series_provider_item_id,
        snapshot_complete=snapshot_complete,
    )
    if selected is None:
        return ()

    result: list[WorkingSetTarget] = []
    for reason, item in selected:
        candidates = [
            offer for offer in offers
            if offer.provider == "jellyfin"
            and offer.principal_scope == principal_scope
            and offer.provider_item_id == item.get("provider_item_id")
            and offer.source_revision == item.get("source_revision")
            and offer.readiness == OfferReadiness.ready
            and offer.height <= max_height
            and required_audio_track_ids.issubset(offer.audio_track_ids)
            and required_subtitle_track_ids.issubset(offer.subtitle_track_ids)
        ]
        if not candidates:
            continue
        offer = min(candidates, key=lambda candidate: (
            -candidate.height, -candidate.width, candidate.offer_id,
        ))
        result.append(WorkingSetTarget(reason, item, offer))
    return tuple(sorted(result, key=lambda target: (
        target.reason, str(target.catalog_item.get("provider_item_id", "")),
    )))


def select_working_set_catalog_items(
    catalog_items: list[dict[str, object]], *, principal_scope: str,
    pinned_movie_work_ids: set[str], selected_series_provider_item_id: str,
    snapshot_complete: bool,
) -> tuple[tuple[str, dict[str, object]], ...] | None:
    """Select policy catalog rows; ``None`` means evidence is incomplete."""
    if not principal_scope.strip() or not selected_series_provider_item_id.strip():
        raise ValueError("Working-set selection requires a viewer scope and selected series identity.")
    if not snapshot_complete:
        return None
    scoped = [
        item for item in catalog_items
        if item.get("principal_scope") == principal_scope
        and item.get("provider") == "jellyfin"
        and item.get("freshness") == "fresh"
    ]
    selected_series = next((
        item for item in scoped
        if item.get("media_type") == "series"
        and item.get("provider_item_id") == selected_series_provider_item_id
    ), None)
    if selected_series is None:
        return None
    selected: list[tuple[str, dict[str, object]]] = []
    for item in scoped:
        if item.get("media_type") != "movie":
            continue
        identity = project_media_identity(
            "jellyfin", str(item.get("provider_item_id", "")), "movie",
            item.get("provider_ids") if isinstance(item.get("provider_ids"), dict) else None,
        )
        if identity is not None and identity["work_id"] in pinned_movie_work_ids:
            selected.append(("pinned_movie", item))
    series_raw = selected_series.get("raw_reference")
    series_id = series_raw.get("Id") if isinstance(series_raw, dict) else None
    if not isinstance(series_id, str) or series_id != selected_series_provider_item_id:
        return None
    episodes = []
    for item in scoped:
        raw = item.get("raw_reference")
        if item.get("media_type") != "episode" or not isinstance(raw, dict):
            continue
        if raw.get("SeriesId") != series_id:
            continue
        season, episode = raw.get("ParentIndexNumber"), raw.get("IndexNumber")
        if (
            not isinstance(season, int) or isinstance(season, bool) or season < 0
            or not isinstance(episode, int) or isinstance(episode, bool) or episode < 0
        ):
            return None
        episodes.append(((season, episode, str(item.get("provider_item_id", ""))), item))
    episodes.sort(key=lambda entry: entry[0])
    selected.extend(("latest_episode", item) for _, item in episodes[-2:])
    return tuple(selected)


def select_indexed_working_set_targets(
    index: object,
    offers: list[DeliveryOffer],
    *,
    principal_scope: str,
    pinned_movie_work_ids: set[str],
    selected_series_provider_item_id: str,
    max_height: int = 1080,
    required_audio_track_ids: frozenset[str] = frozenset(),
    required_subtitle_track_ids: frozenset[str] = frozenset(),
    page_size: int = 500,
) -> tuple[WorkingSetTarget, ...]:
    """Select from one complete Jellyfin sync and browse snapshot.

    Sync and browse revisions are checked across the entire keyset traversal.
    Any incomplete, unavailable, or concurrently changing view yields no
    targets. The index and adapter remain caller owned.
    """
    items = read_indexed_catalog_snapshot(index, principal_scope, page_size=page_size)
    if items is None:
        return ()
    return select_working_set_targets(
        items, offers, principal_scope=principal_scope,
        pinned_movie_work_ids=pinned_movie_work_ids,
        selected_series_provider_item_id=selected_series_provider_item_id,
        snapshot_complete=True, max_height=max_height,
        required_audio_track_ids=required_audio_track_ids,
        required_subtitle_track_ids=required_subtitle_track_ids,
    )


def read_indexed_catalog_snapshot(
    index: object, principal_scope: str, *, page_size: int = 500,
) -> tuple[dict[str, object], ...] | None:
    """Read one revision-stable complete provider catalog or fail closed."""
    if not 1 <= page_size <= 1000:
        raise ValueError("Working-set catalog page size must be between 1 and 1000.")
    sync_before = index.sync_state("jellyfin", principal_scope)
    if sync_before is None or sync_before.get("state") != "complete":
        return None
    items: list[dict[str, object]] = []
    cursor: str | None = None
    browse_revision: int | None = None
    try:
        while True:
            page = index.browse_page(
                principal_scope, provider="jellyfin", include_stale=True,
                limit=page_size, cursor=cursor,
            )
            if browse_revision is None:
                browse_revision = page.snapshot_revision
            elif page.snapshot_revision != browse_revision:
                return None
            items.extend(page.items)
            cursor = page.next_cursor
            if cursor is None:
                break
    except (RuntimeError, ValueError):
        return None
    sync_after = index.sync_state("jellyfin", principal_scope)
    if (
        sync_after is None or sync_after.get("state") != "complete"
        or sync_after.get("snapshot_revision") != sync_before.get("snapshot_revision")
    ):
        return None
    return tuple(items)


class PlacementJobState(StrEnum):
    planned = "planned"
    copying = "copying"
    copied = "copied"
    verified = "verified"
    evicting = "evicting"
    evicted = "evicted"
    failed = "failed"
    cancelled = "cancelled"


@dataclass(frozen=True)
class PlacementCopyReceipt:
    job_id: str
    source_revision: str
    sha256: str
    size_bytes: int
    destination_path: Path
    completed_at: datetime
    already_present: bool

    def __post_init__(self) -> None:
        if not re.fullmatch(r"[A-Za-z0-9._-]{1,128}", self.job_id) or self.job_id in {".", ".."}:
            raise ValueError("Copy receipt job ID is invalid.")
        if not re.fullmatch(r"[0-9a-f]{64}", self.sha256):
            raise ValueError("Copy receipt hash is invalid.")
        if self.size_bytes < 0 or self.completed_at.tzinfo is None or self.completed_at.utcoffset() is None:
            raise ValueError("Copy receipt size or timestamp is invalid.")

    def to_dict(self) -> dict[str, object]:
        return {
            "job_id": self.job_id,
            "source_revision": self.source_revision,
            "sha256": self.sha256,
            "size_bytes": self.size_bytes,
            "destination_path": str(self.destination_path),
            "completed_at": self.completed_at.isoformat(),
            "already_present": self.already_present,
        }

    @classmethod
    def from_dict(cls, payload: dict[str, object]) -> PlacementCopyReceipt:
        data = dict(payload)
        data["destination_path"] = Path(str(data["destination_path"]))
        data["completed_at"] = datetime.fromisoformat(str(data["completed_at"]))
        return cls(**data)


@dataclass(frozen=True)
class PlacementJob:
    job_id: str
    idempotency_key: str
    principal_scope: str
    work_id: str
    source_offer_id: str
    source_path: Path
    source_revision: str
    expected_sha256: str
    staging_root: Path
    destination_root: Path
    relative_destination: str
    max_bytes: int
    source_grant_id: str | None = None
    minimum_free_bytes: int = 0
    expected_size_bytes: int = 0
    state: PlacementJobState = PlacementJobState.planned
    attempts: int = 0
    copy_receipt: PlacementCopyReceipt | None = None
    readback_evidence: OfferEvidence | None = None
    error: str | None = None
    created_at: datetime | None = None
    updated_at: datetime | None = None

    def __post_init__(self) -> None:
        if (
            not re.fullmatch(r"[0-9a-f]{32}", self.job_id)
            or not re.fullmatch(r"[0-9a-f]{64}", self.idempotency_key)
            or self.job_id != self.idempotency_key[:32]
        ):
            raise ValueError("Placement job identity is invalid.")
        if not all(value.strip() for value in (
            self.principal_scope, self.work_id, self.source_offer_id, self.source_revision,
        )):
            raise ValueError("Placement job requires a scope, work, source offer, and revision.")
        if self.source_grant_id is not None and not self.source_grant_id.strip():
            raise ValueError("Placement source grant identity cannot be empty.")
        if not re.fullmatch(r"[0-9a-f]{64}", self.expected_sha256):
            raise ValueError("Placement job content hash is invalid.")
        _relative_destination(self.relative_destination)
        if not self.source_path.is_absolute() or not self.staging_root.is_absolute() or not self.destination_root.is_absolute():
            raise ValueError("Placement job paths must be absolute.")
        if (
            self.max_bytes <= 0 or self.minimum_free_bytes < 0
            or self.expected_size_bytes < 0 or self.attempts < 0
        ):
            raise ValueError("Placement job limits or attempts are invalid.")
        for timestamp in (self.created_at, self.updated_at):
            if timestamp is not None and (timestamp.tzinfo is None or timestamp.utcoffset() is None):
                raise ValueError("Placement job timestamps must be timezone-aware.")
        retained_copy_states = {
            PlacementJobState.copied, PlacementJobState.verified,
            PlacementJobState.evicting, PlacementJobState.evicted,
        }
        if self.state in retained_copy_states and self.copy_receipt is None:
            raise ValueError("A copied placement job requires its verified receipt.")
        if self.state not in retained_copy_states and self.copy_receipt is not None:
            raise ValueError("Only a copied placement job can retain a copy receipt.")
        retained_readback_states = {
            PlacementJobState.verified, PlacementJobState.evicting,
            PlacementJobState.evicted,
        }
        if (self.state in retained_readback_states) != (self.readback_evidence is not None):
            raise ValueError("Only verified or evicted placements can retain destination readback evidence.")

    def to_dict(self) -> dict[str, object]:
        return {
            "job_id": self.job_id,
            "idempotency_key": self.idempotency_key,
            "principal_scope": self.principal_scope,
            "work_id": self.work_id,
            "source_offer_id": self.source_offer_id,
            "source_grant_id": self.source_grant_id,
            "source_path": str(self.source_path),
            "source_revision": self.source_revision,
            "expected_sha256": self.expected_sha256,
            "staging_root": str(self.staging_root),
            "destination_root": str(self.destination_root),
            "relative_destination": self.relative_destination,
            "max_bytes": self.max_bytes,
            "minimum_free_bytes": self.minimum_free_bytes,
            "expected_size_bytes": self.expected_size_bytes,
            "state": self.state.value,
            "attempts": self.attempts,
            "copy_receipt": self.copy_receipt.to_dict() if self.copy_receipt else None,
            "readback_evidence": self.readback_evidence.to_dict() if self.readback_evidence else None,
            "error": self.error,
            "created_at": self.created_at.isoformat() if self.created_at else None,
            "updated_at": self.updated_at.isoformat() if self.updated_at else None,
        }

    @classmethod
    def from_dict(cls, payload: dict[str, object]) -> PlacementJob:
        data = dict(payload)
        data["source_path"] = Path(str(data["source_path"]))
        data["staging_root"] = Path(str(data["staging_root"]))
        data["destination_root"] = Path(str(data["destination_root"]))
        data["state"] = PlacementJobState(data["state"])
        if data.get("copy_receipt") is not None:
            data["copy_receipt"] = PlacementCopyReceipt.from_dict(data["copy_receipt"])
        if data.get("readback_evidence") is not None:
            data["readback_evidence"] = OfferEvidence.from_dict(data["readback_evidence"])
        if "expected_size_bytes" not in data:
            receipt = data.get("copy_receipt")
            inferred_size = receipt.size_bytes if receipt is not None else 0
            if receipt is None:
                for path in (
                    data["source_path"],
                    data["destination_root"] / data["relative_destination"],
                ):
                    try:
                        info = path.lstat()
                    except OSError:
                        continue
                    if stat.S_ISREG(info.st_mode):
                        inferred_size = info.st_size
                        break
            data["expected_size_bytes"] = inferred_size
        for name in ("created_at", "updated_at"):
            if data.get(name) is not None:
                data[name] = datetime.fromisoformat(str(data[name]))
        return cls(**data)


def new_placement_job(
    *,
    principal_scope: str,
    work_id: str,
    source_offer_id: str,
    source_grant_id: str,
    source_path: str | Path,
    source_revision: str,
    expected_sha256: str,
    staging_root: str | Path,
    destination_root: str | Path,
    relative_destination: str,
    max_bytes: int,
    minimum_free_bytes: int = 0,
    now: datetime | None = None,
) -> PlacementJob:
    """Create a deterministic job identity from source revision and target."""
    if not all(value.strip() for value in (
        principal_scope, work_id, source_offer_id, source_grant_id, source_revision,
    )):
        raise ValueError("Placement job requires scope, work, source offer, and source revision.")
    if not re.fullmatch(r"[0-9a-fA-F]{64}", expected_sha256):
        raise ValueError("Expected content hash must be a SHA-256 hex digest.")
    relative = _relative_destination(relative_destination)
    source = Path(source_path)
    staging = Path(staging_root)
    destination = Path(destination_root)
    if not source.is_absolute() or not staging.is_absolute() or not destination.is_absolute():
        raise ValueError("Placement job paths must be absolute.")
    if max_bytes <= 0 or minimum_free_bytes < 0:
        raise ValueError("Placement job size and free-space limits are invalid.")
    try:
        source_info = source.lstat()
    except OSError as exc:
        raise ValueError("Placement source must exist before a job is planned.") from exc
    if not stat.S_ISREG(source_info.st_mode) or source_info.st_size > max_bytes:
        raise ValueError("Placement source must be a regular file within the configured size limit.")
    expected_size_bytes = source_info.st_size
    identity = {
        "principal_scope": principal_scope,
        "work_id": work_id,
        "source_offer_id": source_offer_id,
        "source_revision": source_revision,
        "sha256": expected_sha256.casefold(),
        "destination_root": str(destination),
        "relative_destination": relative.as_posix(),
    }
    identity["source_grant_id"] = source_grant_id
    idempotency_key = hashlib.sha256(
        json.dumps(identity, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    timestamp = now or datetime.now(timezone.utc)
    if timestamp.tzinfo is None or timestamp.utcoffset() is None:
        raise ValueError("Placement job timestamps must be timezone-aware.")
    return PlacementJob(
        job_id=idempotency_key[:32],
        idempotency_key=idempotency_key,
        principal_scope=principal_scope,
        work_id=work_id,
        source_offer_id=source_offer_id,
        source_grant_id=source_grant_id,
        source_path=source,
        source_revision=source_revision,
        expected_sha256=expected_sha256.casefold(),
        staging_root=staging,
        destination_root=destination,
        relative_destination=relative.as_posix(),
        max_bytes=max_bytes,
        minimum_free_bytes=minimum_free_bytes,
        expected_size_bytes=expected_size_bytes,
        created_at=timestamp.astimezone(timezone.utc),
        updated_at=timestamp.astimezone(timezone.utc),
    )


def verified_staged_copy(
    source_path: str | Path,
    staging_root: str | Path,
    destination_root: str | Path,
    relative_destination: str,
    *,
    job_id: str,
    source_revision: str,
    expected_sha256: str,
    max_bytes: int,
    minimum_free_bytes: int = 0,
) -> PlacementCopyReceipt:
    """Serialize a placement target, then perform its restart-safe copy."""
    relative = _relative_destination(relative_destination)
    root = Path(destination_root)
    try:
        root_info = root.lstat()
        if not stat.S_ISDIR(root_info.st_mode):
            raise PlacementError("Destination root must be a real directory.")
        destination = _destination_path(root.resolve(strict=True), relative)
        flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0)
        lock_fd = os.open(destination.parent, flags)
    except PlacementError:
        raise
    except OSError as exc:
        raise PlacementError("Destination parent is unavailable or unsafe.") from exc
    try:
        fcntl.flock(lock_fd, fcntl.LOCK_EX)
        return _verified_staged_copy_unlocked(
            source_path, staging_root, destination_root, relative_destination,
            job_id=job_id, source_revision=source_revision,
            expected_sha256=expected_sha256, max_bytes=max_bytes,
            minimum_free_bytes=minimum_free_bytes,
        )
    finally:
        fcntl.flock(lock_fd, fcntl.LOCK_UN)
        os.close(lock_fd)


def verify_published_destination(
    destination_root: str | Path,
    relative_destination: str,
    *,
    job_id: str,
    source_revision: str,
    expected_sha256: str,
    max_bytes: int,
) -> PlacementCopyReceipt | None:
    """Reconcile only an already-published destination without source access."""
    if not re.fullmatch(r"[A-Za-z0-9._-]{1,128}", job_id) or job_id in {".", ".."}:
        raise ValueError("Placement job ID is invalid.")
    if not source_revision.strip() or not re.fullmatch(r"[0-9a-fA-F]{64}", expected_sha256):
        raise ValueError("Placement destination revision or hash is invalid.")
    if max_bytes <= 0:
        raise ValueError("Maximum copy size must be positive.")
    relative = _relative_destination(relative_destination)
    root = Path(destination_root)
    try:
        info = root.lstat()
        if not stat.S_ISDIR(info.st_mode):
            raise PlacementError("Destination root must be a real directory.")
        destination = _destination_path(root.resolve(strict=True), relative)
        lock_fd = os.open(
            destination.parent,
            os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0),
        )
    except PlacementError:
        raise
    except OSError as exc:
        raise PlacementError("Destination parent is unavailable or unsafe.") from exc
    try:
        fcntl.flock(lock_fd, fcntl.LOCK_EX)
        if not destination.exists() and not destination.is_symlink():
            return None
        if destination.is_symlink() or not destination.is_file():
            raise PlacementError("Destination exists and is not a regular media file.")
        digest, size = _hash_file(destination, max_bytes=max_bytes)
        if digest != expected_sha256.casefold():
            raise PlacementError("Destination already exists with different content.")
        return PlacementCopyReceipt(
            job_id, source_revision, digest, size, destination,
            datetime.now(timezone.utc), True,
        )
    finally:
        fcntl.flock(lock_fd, fcntl.LOCK_UN)
        os.close(lock_fd)


def remove_verified_placement_destination(job: PlacementJob, *, prepare=None) -> bool:
    """Unlink a verified cache file only when no delivery holds a shared lock.

    Parent traversal is descriptor-relative and refuses symlinks. If recovery
    finds the file already absent after a prior unlink, it reports success so
    the durable eviction can finish idempotently.
    """
    if job.copy_receipt is None:
        raise PlacementError("Placement eviction requires a verified copy receipt.")
    relative = _relative_destination(job.relative_destination)
    flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0)
    opened: list[int] = []
    try:
        root_fd = os.open(job.destination_root, flags)
        opened.append(root_fd)
        parent_fd = root_fd
        for component in relative.parts[:-1]:
            parent_fd = os.open(component, flags, dir_fd=parent_fd)
            opened.append(parent_fd)
        name = relative.parts[-1]
        try:
            before_path = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
        except FileNotFoundError:
            if prepare is not None:
                prepare()
            return True
        if not stat.S_ISREG(before_path.st_mode):
            raise PlacementError("Placement eviction found an unsafe destination entry.")
        file_fd = os.open(
            name, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0), dir_fd=parent_fd,
        )
        opened.append(file_fd)
        fcntl.flock(file_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        before = os.fstat(file_fd)
        if (before.st_dev, before.st_ino) != (before_path.st_dev, before_path.st_ino):
            raise PlacementError("Placement destination changed during eviction.")
        digest = hashlib.sha256()
        offset = 0
        while offset < before.st_size:
            chunk = os.pread(file_fd, min(1024 * 1024, before.st_size - offset), offset)
            if not chunk:
                raise PlacementError("Placement destination changed during eviction.")
            digest.update(chunk)
            offset += len(chunk)
        after = os.fstat(file_fd)
        current = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
        signature = (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns)
        if (
            signature != (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns)
            or signature != (current.st_dev, current.st_ino, current.st_size, current.st_mtime_ns)
            or digest.hexdigest() != job.copy_receipt.sha256
        ):
            raise PlacementError("Placement destination no longer matches its verified receipt.")
        if prepare is not None:
            prepare()
        os.unlink(name, dir_fd=parent_fd)
        os.fsync(parent_fd)
        return True
    except BlockingIOError as exc:
        raise PlacementError("Placement copy is held by an active reader.") from exc
    except OSError as exc:
        raise PlacementError("Placement destination could not be safely evicted.") from exc
    finally:
        for descriptor in reversed(opened):
            try:
                os.close(descriptor)
            except OSError:
                pass


def evict_verified_placement_copy(index, job_id: str, *, at: datetime | None = None) -> PlacementJob:
    """Durably withdraw, remove, and finalize one verified cache placement."""
    job = index.get_placement_job(job_id)
    if job is None:
        raise PlacementError("Placement job is unavailable.")
    if job.state == PlacementJobState.evicted:
        return job
    if job.state not in {PlacementJobState.verified, PlacementJobState.evicting}:
        raise PlacementError("Only a verified placement can be evicted.")
    remove_verified_placement_destination(
        job, prepare=lambda: index.begin_placement_eviction(job_id, at=at),
    )
    return index.complete_placement_eviction(job_id, at=at)


def run_placement_copy(index, job_id: str) -> PlacementJob:
    """Run or recover one persisted job; a copy receipt still awaits indexing."""
    job = index.get_placement_job(job_id)
    if job is None:
        raise PlacementError("Placement job is unavailable.")
    if job.state in {
        PlacementJobState.verified, PlacementJobState.evicting,
        PlacementJobState.evicted,
    }:
        return job
    try:
        published = verify_published_destination(
            job.destination_root, job.relative_destination, job_id=job.job_id,
            source_revision=job.source_revision, expected_sha256=job.expected_sha256,
            max_bytes=job.max_bytes,
        )
    except PlacementError as exc:
        index.mark_placement_failed(job_id, str(exc))
        raise
    if published is not None and job.state != PlacementJobState.planned:
        return index.mark_placement_copied(job_id, published)
    capacity = index.placement_capacity_usage(job.destination_root)
    minimum_free_bytes = max(
        job.minimum_free_bytes,
        capacity["minimum_free_bytes"] if capacity is not None else 0,
    )
    try:
        job = index.mark_placement_copying(job_id)
    except PlacementAuthorizationError as exc:
        index.mark_placement_failed(job_id, str(exc))
        raise
    try:
        receipt = verified_staged_copy(
            job.source_path,
            job.staging_root,
            job.destination_root,
            job.relative_destination,
            job_id=job.job_id,
            source_revision=job.source_revision,
            expected_sha256=job.expected_sha256,
            max_bytes=job.max_bytes,
            minimum_free_bytes=minimum_free_bytes,
        )
    except (PlacementError, OSError) as exc:
        error = str(exc) if isinstance(exc, PlacementError) else "Placement filesystem operation failed."
        index.mark_placement_failed(job_id, error)
        if isinstance(exc, PlacementError):
            raise
        raise PlacementError(error) from exc
    return index.mark_placement_copied(job_id, receipt)


def recover_stale_placement_copies(
    index,
    *,
    before: datetime,
    limit: int = 100,
) -> tuple[PlacementJob, ...]:
    """Retry persisted copy attempts that a worker left in ``copying``.

    Callers choose a cutoff longer than the normal maximum copy duration.
    Target-level filesystem locks and content verification make overlapping
    recovery with a delayed worker idempotent.
    """
    recovered: list[PlacementJob] = []
    for job in index.list_stale_placement_jobs(before=before, limit=limit):
        try:
            recovered.append(run_placement_copy(index, job.job_id))
        except PlacementAuthorizationError as exc:
            index.mark_placement_failed(job.job_id, str(exc))
            current = index.get_placement_job(job.job_id)
            if current is None:
                raise PlacementError("Recovered placement job disappeared from the index.")
            recovered.append(current)
        except PlacementError:
            current = index.get_placement_job(job.job_id)
            if current is None:
                raise PlacementError("Recovered placement job disappeared from the index.")
            recovered.append(current)
    return tuple(recovered)


def _verified_staged_copy_unlocked(
    source_path: str | Path,
    staging_root: str | Path,
    destination_root: str | Path,
    relative_destination: str,
    *,
    job_id: str,
    source_revision: str,
    expected_sha256: str,
    max_bytes: int,
    minimum_free_bytes: int,
) -> PlacementCopyReceipt:
    """Copy a stable source into staging, verify it, and publish without overwrite.

    The staging directory must be outside the library scan root and on the
    same filesystem so publication can use an atomic hard link. The final
    parent directory must already exist. This function does not establish
    Jellyfin visibility, a playback grant, or destination readiness.
    """
    if not re.fullmatch(r"[A-Za-z0-9._-]{1,128}", job_id) or job_id in {".", ".."}:
        raise ValueError("Placement job ID is invalid.")
    if not source_revision.strip():
        raise ValueError("Source revision is required.")
    if not re.fullmatch(r"[0-9a-fA-F]{64}", expected_sha256):
        raise ValueError("Expected content hash must be a SHA-256 hex digest.")
    if max_bytes <= 0:
        raise ValueError("Maximum copy size must be positive.")
    if minimum_free_bytes < 0:
        raise ValueError("Minimum free-space reserve cannot be negative.")

    relative = _relative_destination(relative_destination)

    source = Path(source_path)
    stage_root = Path(staging_root)
    library_root = Path(destination_root)
    try:
        stage_info = stage_root.lstat()
        library_info = library_root.lstat()
        if not stat.S_ISDIR(stage_info.st_mode) or not stat.S_ISDIR(library_info.st_mode):
            raise PlacementError("Staging and destination roots must be existing real directories.")
        stage_real = stage_root.resolve(strict=True)
        library_real = library_root.resolve(strict=True)
        if stage_real == library_real or library_real in stage_real.parents:
            raise PlacementError("Staging must be outside the destination scan root.")
        destination = _destination_path(library_real, relative)
        parent_info = destination.parent.stat()
        if stage_info.st_dev != parent_info.st_dev:
            raise PlacementError("Staging and destination must share a filesystem for atomic publication.")
    except OSError as exc:
        raise PlacementError("Source or placement directory is unavailable.") from exc

    stage_key = hashlib.sha256(f"{job_id}\0{destination}".encode()).hexdigest()[:32]
    stage_file = stage_real / f".{stage_key}.staged"
    partial_file = stage_real / f".{stage_key}.part"
    expected = expected_sha256.casefold()
    if destination.exists() or destination.is_symlink():
        if destination.is_symlink() or not destination.is_file():
            raise PlacementError("Destination exists and is not a regular media file.")
        digest, size = _hash_file(destination, max_bytes=max_bytes)
        if digest != expected:
            raise PlacementError("Destination already exists with different content.")
        return PlacementCopyReceipt(
            job_id, source_revision, digest, size, destination,
            datetime.now(timezone.utc), True,
        )

    staged_digest: str | None = None
    if stage_file.exists() or stage_file.is_symlink():
        if stage_file.is_symlink() or not stage_file.is_file():
            raise PlacementError("Staging artifact is not a regular file.")
        staged_digest, _ = _hash_file(stage_file, max_bytes=max_bytes)
    if staged_digest != expected:
        if partial_file.exists() or partial_file.is_symlink():
            if partial_file.is_symlink() or not partial_file.is_file():
                raise PlacementError("Partial staging artifact is not a regular file.")
            partial_file.unlink()
        stage_file.unlink(missing_ok=True)
        try:
            source_info = source.lstat()
        except OSError as exc:
            raise PlacementError("Source is unavailable for the placement copy.") from exc
        if not stat.S_ISREG(source_info.st_mode):
            raise PlacementError("Source must be a regular file and cannot be a symlink.")
        if source_info.st_size > max_bytes:
            raise PlacementError("Source exceeds the configured copy-size limit.")
        if shutil.disk_usage(stage_real).free < source_info.st_size + minimum_free_bytes:
            raise PlacementError("Placement filesystem does not have the required free-space headroom.")
        _copy_source(source, partial_file, expected, max_bytes)
        os.replace(partial_file, stage_file)
        _fsync_directory(stage_real)
        staged_digest, _ = _hash_file(stage_file, max_bytes=max_bytes)
    if staged_digest != expected:
        raise PlacementError("Staged copy does not match the expected source content hash.")

    try:
        os.link(stage_file, destination, follow_symlinks=False)
    except FileExistsError:
        digest, size = _hash_file(destination, max_bytes=max_bytes)
        if digest != expected:
            raise PlacementError("Destination appeared during publication with different content.")
        stage_file.unlink(missing_ok=True)
        _fsync_directory(stage_real)
        return PlacementCopyReceipt(
            job_id, source_revision, digest, size, destination,
            datetime.now(timezone.utc), True,
        )
    except OSError as exc:
        raise PlacementError("Verified staging artifact could not be published atomically.") from exc

    _fsync_directory(destination.parent)
    stage_file.unlink(missing_ok=True)
    _fsync_directory(stage_real)
    digest, size = _hash_file(destination, max_bytes=max_bytes)
    if digest != expected:
        raise PlacementError("Published destination failed content verification.")
    return PlacementCopyReceipt(
        job_id, source_revision, digest, size, destination,
        datetime.now(timezone.utc), False,
    )


def _destination_path(root: Path, relative: PurePosixPath) -> Path:
    current = root
    for component in relative.parts[:-1]:
        current = current / component
        info = current.lstat()
        if not stat.S_ISDIR(info.st_mode):
            raise PlacementError("Destination parent path contains a symlink or non-directory.")
    return current / relative.parts[-1]


def _relative_destination(value: str) -> PurePosixPath:
    relative = PurePosixPath(value)
    if (
        not value
        or relative.is_absolute()
        or relative.as_posix() != value
        or "\\" in value
        or any(part in {"", ".", ".."} for part in relative.parts)
    ):
        raise ValueError("Destination must be a normalized relative path without traversal.")
    return relative


def _copy_source(source: Path, destination: Path, expected_hash: str, max_bytes: int) -> None:
    source_flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    destination_flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    digest = hashlib.sha256()
    total = 0
    try:
        source_fd = os.open(source, source_flags)
        before = os.fstat(source_fd)
        if not stat.S_ISREG(before.st_mode):
            raise PlacementError("Source changed to a non-regular file before copy.")
        with os.fdopen(source_fd, "rb") as input_file:
            destination_fd = os.open(destination, destination_flags, 0o600)
            with os.fdopen(destination_fd, "wb") as output_file:
                while chunk := input_file.read(1024 * 1024):
                    total += len(chunk)
                    if total > max_bytes:
                        raise PlacementError("Source exceeds the configured copy-size limit.")
                    digest.update(chunk)
                    output_file.write(chunk)
                output_file.flush()
                os.fsync(output_file.fileno())
            after = os.fstat(input_file.fileno())
        source_path_info = source.lstat()
    except PlacementError:
        destination.unlink(missing_ok=True)
        raise
    except OSError as exc:
        destination.unlink(missing_ok=True)
        raise PlacementError("Source could not be copied into private staging.") from exc
    if _stat_signature(before) != _stat_signature(after) or _stat_signature(after) != _stat_signature(source_path_info):
        destination.unlink(missing_ok=True)
        raise PlacementError("Source changed while the placement copy was running.")
    if digest.hexdigest() != expected_hash:
        destination.unlink(missing_ok=True)
        raise PlacementError("Source bytes do not match the expected content hash.")


def _stat_signature(info: os.stat_result) -> tuple[int, int, int, int, int]:
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def _hash_file(path: Path, *, max_bytes: int) -> tuple[str, int]:
    digest = hashlib.sha256()
    total = 0
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags)
        with os.fdopen(fd, "rb") as input_file:
            while chunk := input_file.read(1024 * 1024):
                total += len(chunk)
                if total > max_bytes:
                    raise PlacementError("Media file exceeds the configured copy-size limit.")
                digest.update(chunk)
    except PlacementError:
        raise
    except OSError as exc:
        raise PlacementError("Media file could not be verified.") from exc
    return digest.hexdigest(), total


def _fsync_directory(path: Path) -> None:
    flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0)
    fd = os.open(path, flags)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)
