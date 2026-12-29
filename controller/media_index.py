# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Durable, provider-neutral catalog observations with explicit viewer scopes.

This index stores scoped catalog, delivery-offer, and grant observations, not
media bytes or provider credentials. It does not infer cross-provider identity
from titles; an operator must explicitly review a native file's external work
identity while the source revision is current.
"""

from __future__ import annotations

import base64
import binascii
from contextlib import closing
from dataclasses import dataclass, replace
from datetime import datetime, timedelta, timezone
from enum import StrEnum
import hashlib
import hmac
import json
import math
import os
from pathlib import Path
import re
import secrets
import sqlite3
import stat
import tempfile
from typing import Any, Iterable, Mapping
import unicodedata
import uuid

if __package__:
    from .delivery_offers import (
        DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant,
        OfferReadiness, OfferRequest, OfferSelection, select_delivery_offer,
    )
    from .media_placement import (
        PlacementAuthorizationError, PlacementCopyReceipt, PlacementJob,
        PlacementJobState, PlacementPolicy,
    )
    from .media_optimization import OptimizationJob, OptimizationJobState, OptimizationPolicy
    from .media_identity import project_media_identity
    from .media_workflow import (
        MediaCaptureKind, MediaWorkflowDefinition, MediaWorkflowJob, MediaWorkflowJobState,
        MediaWorkflowStepKind,
    )
    from .media_tuner import TunerRecordingReservation, TunerReservationState
    from .media_acquisition import AcquisitionRecord, AcquisitionState
else:
    from delivery_offers import (
        DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant,
        OfferReadiness, OfferRequest, OfferSelection, select_delivery_offer,
    )
    from media_placement import (
        PlacementAuthorizationError, PlacementCopyReceipt, PlacementJob,
        PlacementJobState, PlacementPolicy,
    )
    from media_optimization import OptimizationJob, OptimizationJobState, OptimizationPolicy
    from media_identity import project_media_identity
    from media_workflow import (
        MediaCaptureKind, MediaWorkflowDefinition, MediaWorkflowJob, MediaWorkflowJobState,
        MediaWorkflowStepKind,
    )
    from media_tuner import TunerRecordingReservation, TunerReservationState
    from media_acquisition import AcquisitionRecord, AcquisitionState


class CatalogError(RuntimeError):
    """The local catalog cannot safely record or return an observation."""


class OptimizationAuthorizationError(CatalogError):
    """A policy job's persisted source offer no longer authorizes processing."""


class InvalidCatalogCursor(CatalogError):
    """A search cursor is malformed, tampered with, or bound to other filters."""


class StaleCatalogCursor(CatalogError):
    """The catalog changed after the cursor's snapshot was created."""


class CatalogSearchTooBroad(CatalogError):
    """A substring query exceeded its bounded SQLite execution budget."""


# SQLite's progress handler runs once per 1,000 virtual-machine instructions.
# Prefix queries use the title index and do not consume this substring budget.
SUBSTRING_SEARCH_VM_BUDGET = 1_000_000


class CatalogFreshness(StrEnum):
    fresh = "fresh"
    stale = "stale"
    unknown = "unknown"


@dataclass(frozen=True)
class ProviderMediaItem:
    provider: str
    provider_item_id: str
    principal_scope: str
    title: str
    media_type: str
    source_revision: str
    raw_reference: dict[str, Any]
    release_year: int | None = None
    provider_ids: dict[str, str] | None = None
    observed_at: str | None = None

    def __post_init__(self) -> None:
        for value in (self.provider, self.provider_item_id, self.principal_scope,
                      self.title, self.media_type, self.source_revision):
            if not value or not value.strip():
                raise ValueError("Provider identity, scope, title, type, and revision are required.")
        when = self.observed_at or datetime.now(timezone.utc).isoformat()
        try:
            parsed = datetime.fromisoformat(when.replace("Z", "+00:00"))
        except ValueError as exc:
            raise ValueError("Catalog observation time must be ISO 8601.") from exc
        if parsed.tzinfo is None or parsed.utcoffset() is None:
            raise ValueError("Catalog observation time must include a timezone.")
        object.__setattr__(self, "observed_at", parsed.astimezone(timezone.utc).isoformat())
        if self.release_year is not None and not 1800 <= self.release_year <= 3000:
            raise ValueError("Release year is outside the supported range.")
        if self.provider_ids is not None and any(not key or not value for key, value in self.provider_ids.items()):
            raise ValueError("Provider ID namespaces and values must be non-empty.")

    def to_dict(self, *, freshness: CatalogFreshness = CatalogFreshness.fresh) -> dict[str, Any]:
        return {
            "provider": self.provider,
            "provider_item_id": self.provider_item_id,
            "principal_scope": self.principal_scope,
            "title": self.title,
            "media_type": self.media_type,
            "release_year": self.release_year,
            "provider_ids": dict(self.provider_ids or {}),
            "raw_reference": self.raw_reference,
            "source_revision": self.source_revision,
            "observed_at": self.observed_at,
            "freshness": freshness.value,
        }


@dataclass(frozen=True)
class SyncResult:
    provider: str
    principal_scope: str
    received: int
    stale_marked: int
    completed: bool
    full_scan: bool
    cursor: str | None
    checked_at: str


@dataclass(frozen=True)
class CatalogPage:
    items: tuple[dict[str, Any], ...]
    next_cursor: str | None
    snapshot_revision: int


@dataclass(frozen=True)
class HlsSessionRecord:
    session_id: str
    principal_scope: str
    offer_id: str
    grant_id: str
    offer: DeliveryOffer
    package_root: Path
    source_sha256: str
    source_revision: str
    total_bytes: int
    expires_at: datetime
    audio_stream_index: int | None = None
    audio_language: str | None = None
    subtitle_stream_index: int | None = None
    subtitle_language: str | None = None
    subtitle_kind: str | None = None


def _placement_job_identity(job: PlacementJob) -> tuple[Any, ...]:
    return (
        job.job_id, job.idempotency_key, job.principal_scope, job.work_id,
        job.source_offer_id, job.source_grant_id, job.source_path, job.source_revision,
        job.expected_sha256, job.staging_root, job.destination_root,
        job.relative_destination, job.max_bytes, job.minimum_free_bytes,
        job.expected_size_bytes,
    )


def _optimization_job_identity(job: OptimizationJob) -> tuple[Any, ...]:
    return (
        job.job_id, job.idempotency_key, job.principal_scope, job.work_id,
        job.policy_id, job.policy_revision, job.source_revision, job.source_path,
        job.source_offer_id, job.source_grant_id,
        job.source_sha256, job.expected_size_bytes, job.staging_root,
        job.max_output_bytes, job.destination_root, job.relative_destination,
        job.target_video_codec, job.minimum_savings_fraction,
        job.minimum_mean_vmaf, job.minimum_free_bytes,
    )


def _title_key(value: str) -> str:
    return unicodedata.normalize("NFKC", value).casefold()


def _stable_file_fingerprint(path: Path, *, hash_content: bool) -> tuple[os.stat_result, str | None]:
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(path, flags)
    except OSError as exc:
        raise CatalogError("Capacity inventory could not open a file safely.") from exc
    digest = hashlib.sha256() if hash_content else None
    try:
        before = os.fstat(fd)
        if not stat.S_ISREG(before.st_mode):
            raise CatalogError("Capacity inventory found a non-regular file.")
        if digest is not None:
            with os.fdopen(fd, "rb", closefd=False) as stream:
                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(chunk)
        after = os.fstat(fd)
        path_after = os.stat(path, follow_symlinks=False)
        identity_before = (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns)
        identity_after = (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns)
        path_identity = (
            path_after.st_dev, path_after.st_ino, path_after.st_size, path_after.st_mtime_ns,
        )
        if identity_before != identity_after or identity_after != path_identity:
            raise CatalogError("Capacity inventory file changed during its scan.")
        return after, digest.hexdigest() if digest is not None else None
    except CatalogError:
        raise
    except OSError as exc:
        raise CatalogError("Capacity inventory file changed or became unavailable.") from exc
    finally:
        os.close(fd)


def _escape_like(value: str) -> str:
    return value.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")


class MediaIndex:
    """SQLite catalog with transactional sync and exact principal scoping.

    Callers must authorize ``principal_scope`` before using search or sync.
    This persistence layer enforces scope equality, but is not itself an
    authorization decision point. Stored delivery readiness is observed
    evidence; this database does not establish residency or grant validity.
    """

    def __init__(self, path: str | Path) -> None:
        self.path = Path(path)
        with closing(self._connect()) as db:
            self._initialize_schema(db)

    def _connect(self) -> sqlite3.Connection:
        try:
            fd = os.open(self.path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        except OSError as exc:
            raise CatalogError("Catalog database could not be opened safely.") from exc
        try:
            if os.fstat(fd).st_mode & 0o077:
                raise CatalogError("Catalog database must be private to the local operator.")
        finally:
            os.close(fd)
        try:
            for suffix in ("-wal", "-shm"):
                try:
                    sidecar_fd = os.open(
                        Path(f"{self.path}{suffix}"), os.O_RDONLY | os.O_NOFOLLOW,
                    )
                except FileNotFoundError:
                    continue
                except OSError as exc:
                    raise CatalogError("Catalog database sidecar could not be opened safely.") from exc
                try:
                    if os.fstat(sidecar_fd).st_mode & 0o077:
                        raise CatalogError("Catalog database sidecars must be private to the local operator.")
                finally:
                    os.close(sidecar_fd)
            db = sqlite3.connect(self.path, timeout=10)
            db.execute("PRAGMA foreign_keys=ON")
            db.execute("PRAGMA busy_timeout=10000")
            return db
        except CatalogError:
            raise
        except (OSError, sqlite3.Error) as exc:
            raise CatalogError("Catalog database could not be opened safely.") from exc

    def backup(self, destination: str | Path) -> Path:
        """Create a private, consistent SQLite snapshot without overwriting files."""
        target = Path(destination)
        if not target.is_absolute() or target == self.path:
            raise ValueError("Backup destination must be an absolute path distinct from the index.")
        parent = target.parent
        try:
            parent_info = parent.lstat()
            if not stat.S_ISDIR(parent_info.st_mode):
                raise CatalogError("Backup destination directory is unsafe.")
            canonical_parent = parent.resolve(strict=True)
            final_target = canonical_parent / target.name
            if final_target.exists() or final_target.is_symlink():
                raise CatalogError("Backup destination already exists.")
        except CatalogError:
            raise
        except OSError as exc:
            raise CatalogError("Backup destination directory is unavailable.") from exc
        temporary_path: Path | None = None
        try:
            fd, temporary_name = tempfile.mkstemp(prefix=".ozma-media-backup-", dir=canonical_parent)
            temporary_path = Path(temporary_name)
            os.fchmod(fd, 0o600)
            os.close(fd)
            with closing(self._connect()) as source, closing(sqlite3.connect(temporary_path)) as backup_db:
                source.backup(backup_db)
                integrity = backup_db.execute("PRAGMA integrity_check").fetchone()
                if integrity is None or integrity[0] != "ok":
                    raise CatalogError("Media index backup failed its integrity check.")
            backup_fd = os.open(temporary_path, os.O_RDONLY | os.O_NOFOLLOW)
            try:
                if os.fstat(backup_fd).st_mode & 0o077:
                    raise CatalogError("Media index backup permissions are not private.")
                os.fsync(backup_fd)
            finally:
                os.close(backup_fd)
            os.link(temporary_path, final_target, follow_symlinks=False)
            temporary_path.unlink()
            directory_fd = os.open(
                canonical_parent,
                os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0),
            )
            try:
                os.fsync(directory_fd)
            finally:
                os.close(directory_fd)
            return final_target
        except CatalogError:
            raise
        except (OSError, sqlite3.Error) as exc:
            raise CatalogError("Media index backup could not be completed safely.") from exc
        finally:
            if temporary_path is not None:
                for path in (temporary_path, Path(f"{temporary_path}-wal"), Path(f"{temporary_path}-shm")):
                    try:
                        path.unlink()
                    except FileNotFoundError:
                        pass

    @staticmethod
    def restore_backup(source: str | Path, destination: str | Path) -> Path:
        """Restore a private index snapshot to a new path without replacing any file."""
        source_path = Path(source)
        target = Path(destination)
        if (
            not source_path.is_absolute() or not target.is_absolute()
            or source_path.resolve(strict=False) == target.resolve(strict=False)
        ):
            raise ValueError("Restore source and destination must be distinct absolute paths.")
        temporary_path: Path | None = None
        source_fd: int | None = None
        try:
            source_info = source_path.lstat()
            if not stat.S_ISREG(source_info.st_mode) or stat.S_ISLNK(source_info.st_mode):
                raise CatalogError("Restore source must be a regular file.")
            if source_info.st_mode & 0o077:
                raise CatalogError("Restore source permissions must be private to the operator.")
            parent_info = target.parent.lstat()
            if not stat.S_ISDIR(parent_info.st_mode) or stat.S_ISLNK(parent_info.st_mode):
                raise CatalogError("Restore destination directory is unsafe.")
            canonical_parent = target.parent.resolve(strict=True)
            final_target = canonical_parent / target.name
            if final_target.exists() or final_target.is_symlink():
                raise CatalogError("Restore destination already exists.")
            source_fd = os.open(source_path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
            opened_info = os.fstat(source_fd)
            if (source_info.st_dev, source_info.st_ino) != (opened_info.st_dev, opened_info.st_ino):
                raise CatalogError("Restore source changed while it was opened.")
            temp_fd, temp_name = tempfile.mkstemp(prefix=".ozma-media-restore-", dir=canonical_parent)
            temporary_path = Path(temp_name)
            os.fchmod(temp_fd, 0o600)
            with os.fdopen(temp_fd, "wb") as target_stream, os.fdopen(os.dup(source_fd), "rb") as source_stream:
                while chunk := source_stream.read(1024 * 1024):
                    target_stream.write(chunk)
                target_stream.flush()
                os.fsync(target_stream.fileno())
            after_info = os.fstat(source_fd)
            if (
                opened_info.st_dev, opened_info.st_ino, opened_info.st_size, opened_info.st_mtime_ns
            ) != (after_info.st_dev, after_info.st_ino, after_info.st_size, after_info.st_mtime_ns):
                raise CatalogError("Restore source changed while it was copied.")
            with closing(sqlite3.connect(f"{temporary_path.as_uri()}?mode=ro", uri=True)) as restored_db:
                integrity = restored_db.execute("PRAGMA integrity_check").fetchone()
                tables = {row[0] for row in restored_db.execute(
                    "SELECT name FROM sqlite_master WHERE type='table'",
                )}
            if integrity is None or integrity[0] != "ok" or not {
                "provider_media_items", "media_scope_revisions", "media_playback_progress",
            }.issubset(tables):
                raise CatalogError("Restore source is not a valid Ozma media index snapshot.")
            os.link(temporary_path, final_target, follow_symlinks=False)
            temporary_path.unlink()
            directory_fd = os.open(
                canonical_parent,
                os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0),
            )
            try:
                os.fsync(directory_fd)
            finally:
                os.close(directory_fd)
            return final_target
        except (OSError, sqlite3.Error) as exc:
            raise CatalogError("Media index restore could not be completed safely.") from exc
        finally:
            if source_fd is not None:
                os.close(source_fd)
            if temporary_path is not None:
                for path in (temporary_path, Path(f"{temporary_path}-wal"), Path(f"{temporary_path}-shm")):
                    try:
                        path.unlink()
                    except FileNotFoundError:
                        pass

    def record_migration_import(
        self,
        migration_id: str,
        manifest_sha256: str,
        viewer_mappings: Iterable[Mapping[str, Any]],
        adoptions: Iterable[Mapping[str, Any]],
        catalog_items: Iterable[Mapping[str, Any]],
        root_mappings: Iterable[Mapping[str, str]],
        collections: Iterable[Mapping[str, Any]],
        artworks: Iterable[Mapping[str, Any]] = (),
    ) -> dict[str, int]:
        """Persist an idempotent, in-place media adoption after a ready preflight.

        Only root-relative paths are stored. Adopted files are always marked
        shared and cannot become retirement candidates through this API.
        Repeated imports update the existing provider item record in place.
        """
        try:
            normalized_id = str(uuid.UUID(migration_id))
        except (ValueError, TypeError, AttributeError) as exc:
            raise ValueError("Migration ID must be a UUID.") from exc
        if not re.fullmatch(r"[0-9a-f]{64}", manifest_sha256):
            raise ValueError("Migration manifest digest must be a SHA-256 hex digest.")
        mappings = [dict(row) for row in viewer_mappings]
        assets = [dict(row) for row in adoptions]
        items = [dict(row) for row in catalog_items]
        roots = [dict(row) for row in root_mappings]
        imported_collections = [dict(row) for row in collections]
        imported_artworks = [dict(row) for row in artworks]
        if not mappings or len(mappings) > 1000 or len(assets) > 1_000_000 or len(items) > 1_000_000:
            raise ValueError("Migration import viewer or asset count is outside supported bounds.")
        normalized_mappings: list[tuple[str, str, str, str, str | None]] = []
        normalized_library_access: list[tuple[str, bool, str]] = []
        for mapping in mappings:
            base_fields = {"provider_user_id", "ozma_user_id", "principal_scope"}
            if frozenset(mapping) not in {
                frozenset(base_fields), frozenset(base_fields | {"library_access"}),
            }:
                raise ValueError("Migration viewer mapping fields are invalid.")
            try:
                provider_user_id = str(uuid.UUID(mapping["provider_user_id"]))
                ozma_user_id = str(uuid.UUID(mapping["ozma_user_id"]))
            except (ValueError, TypeError, AttributeError) as exc:
                raise ValueError("Migration viewer mappings require UUID identities.") from exc
            scope = mapping["principal_scope"]
            if not isinstance(scope, str) or not re.fullmatch(r"[A-Za-z0-9._:@/-]{1,256}", scope):
                raise ValueError("Migration viewer principal scope is invalid.")
            access_json: str | None = None
            if "library_access" in mapping:
                access = mapping["library_access"]
                if (
                    not isinstance(access, dict)
                    or set(access) != {"enable_all_folders", "enabled_folder_ids"}
                    or not isinstance(access["enable_all_folders"], bool)
                    or not isinstance(access["enabled_folder_ids"], (tuple, list))
                    or len(access["enabled_folder_ids"]) > 10_000
                ):
                    raise ValueError("Migration viewer library access policy is invalid.")
                try:
                    folder_ids = sorted({
                        str(uuid.UUID(value)) for value in access["enabled_folder_ids"]
                    })
                except (ValueError, TypeError, AttributeError) as exc:
                    raise ValueError("Migration viewer library access IDs must be UUIDs.") from exc
                if len(folder_ids) != len(access["enabled_folder_ids"]):
                    raise ValueError("Migration viewer library access repeats a folder ID.")
                access_json = json.dumps({
                    "enable_all_folders": access["enable_all_folders"],
                    "enabled_folder_ids": folder_ids,
                }, sort_keys=True, separators=(",", ":"))
                normalized_library_access.append((scope, access["enable_all_folders"], access_json))
            normalized_mappings.append(("jellyfin", provider_user_id, ozma_user_id, scope, access_json))
        source_ids = [row[1] for row in normalized_mappings]
        accounts = [row[2] for row in normalized_mappings]
        scopes = [row[3] for row in normalized_mappings]
        if len(set(source_ids)) != len(source_ids) or len(set(accounts)) != len(accounts) or len(set(scopes)) != len(scopes):
            raise ValueError("Migration viewer mappings must have unique source IDs, accounts, and scopes.")

        normalized_assets: list[tuple[str, str, str, str, str, int, str, str]] = []
        mapping_scopes = set(scopes)
        for asset in assets:
            expected = {
                "principal_scope", "provider_item_id", "root_id", "relative_path",
                "size_bytes", "source_revision", "content_sha256",
            }
            if set(asset) != expected:
                raise ValueError("Migration adopted asset fields are invalid.")
            scope = asset["principal_scope"]
            item_id = asset["provider_item_id"]
            root_id = asset["root_id"]
            relative = asset["relative_path"]
            size = asset["size_bytes"]
            revision = asset["source_revision"]
            content_sha256 = asset["content_sha256"]
            if (
                not isinstance(scope, str) or scope not in mapping_scopes
                or not isinstance(item_id, str) or not item_id.strip()
                or len(item_id) > 256 or not isinstance(root_id, str)
                or not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", root_id)
                or not isinstance(relative, str) or not relative or len(relative) > 4096
                or "\\" in relative or "\x00" in relative
                or Path(relative).is_absolute() or ".." in Path(relative).parts
                or Path(relative).as_posix() != relative
                or not isinstance(size, int) or isinstance(size, bool) or size <= 0
                or not isinstance(revision, str) or not revision or len(revision) > 256
                or not isinstance(content_sha256, str) or not re.fullmatch(r"[0-9a-f]{64}", content_sha256)
            ):
                raise ValueError("Migration adopted asset identity or relative path is invalid.")
            normalized_assets.append((
                "jellyfin", scope, item_id, root_id, relative, size, revision, content_sha256,
            ))
        asset_ids = [(row[0], row[1], row[2]) for row in normalized_assets]
        if len(asset_ids) != len(set(asset_ids)):
            raise ValueError("Migration import repeats a provider item within one viewer scope.")
        normalized_items: list[dict[str, Any]] = []
        item_ids: set[tuple[str, str, str]] = set()
        for item in items:
            expected = {
                "principal_scope", "provider_item_id", "title", "media_type", "release_year",
                "provider_ids", "raw_reference", "source_revision", "observed_at",
            }
            if set(item) != expected:
                raise ValueError("Migration catalog item fields are invalid.")
            scope = item["principal_scope"]
            item_id = item["provider_item_id"]
            title = item["title"]
            media_type = item["media_type"]
            provider_ids = item["provider_ids"]
            raw = item["raw_reference"]
            revision = item["source_revision"]
            observed_at = item["observed_at"]
            release_year = item["release_year"]
            if (
                not isinstance(scope, str) or scope not in mapping_scopes
                or not isinstance(item_id, str) or not item_id.strip() or len(item_id) > 256
                or not isinstance(title, str) or not title.strip() or len(title) > 1000
                or media_type not in {"movie", "series", "episode"}
                or (release_year is not None and (
                    not isinstance(release_year, int) or isinstance(release_year, bool)
                    or not 1800 <= release_year <= 3000
                ))
                or not isinstance(provider_ids, dict)
                or any(not isinstance(key, str) or not key or not isinstance(value, str) or not value
                       for key, value in provider_ids.items())
                or not isinstance(raw, dict)
                or any(key.casefold() in {"path", "mediasources", "externalurls"} for key in raw)
                or not isinstance(revision, str) or not revision or len(revision) > 256
                or not isinstance(observed_at, str)
            ):
                raise ValueError("Migration catalog item identity or provider projection is invalid.")
            try:
                parsed_observed_at = datetime.fromisoformat(observed_at.replace("Z", "+00:00"))
            except ValueError as exc:
                raise ValueError("Migration catalog observation time is invalid.") from exc
            if parsed_observed_at.tzinfo is None or parsed_observed_at.utcoffset() is None:
                raise ValueError("Migration catalog observation time must include a timezone.")
            identity = ("jellyfin", scope, item_id)
            if identity in item_ids:
                raise ValueError("Migration import repeats a catalog item within one viewer scope.")
            item_ids.add(identity)
            normalized_items.append(item)
        if not item_ids or any((provider, scope, item_id) not in item_ids for provider, scope, item_id in asset_ids):
            raise ValueError("Every adopted file must match an imported provider catalog item.")
        normalized_roots: list[tuple[str, str, str]] = []
        for root in roots:
            if set(root) != {"principal_scope", "root_id", "local_root"}:
                raise ValueError("Migration root mapping fields are invalid.")
            scope, root_id, local_root = root["principal_scope"], root["root_id"], root["local_root"]
            path = Path(local_root) if isinstance(local_root, str) else None
            if (
                not isinstance(scope, str) or scope not in mapping_scopes
                or not isinstance(root_id, str) or not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", root_id)
                or path is None or not path.is_absolute()
            ):
                raise ValueError("Migration root mapping identity or path is invalid.")
            try:
                info = path.lstat()
                if not stat.S_ISDIR(info.st_mode) or stat.S_ISLNK(info.st_mode):
                    raise ValueError("Migration local root must be a real directory.")
                canonical_root = str(path.resolve(strict=True))
            except OSError as exc:
                raise ValueError("Migration local root is unavailable.") from exc
            normalized_roots.append((scope, root_id, canonical_root))
        if not normalized_roots or len({(scope, root_id) for scope, root_id, _path in normalized_roots}) != len(normalized_roots):
            raise ValueError("Migration root mappings must be non-empty and unique.")
        root_keys = {(scope, root_id) for scope, root_id, _path in normalized_roots}
        if any((row[1], row[3]) not in root_keys for row in normalized_assets):
            raise ValueError("Every adopted file must match an imported viewer root.")
        normalized_collections: list[tuple[str, str, str, str, str, tuple[str, ...]]] = []
        collection_keys: set[tuple[str, str]] = set()
        membership_count = 0
        for collection in imported_collections:
            expected = {
                "principal_scope", "collection_id", "title", "source_revision",
                "raw_reference", "member_provider_item_ids",
            }
            if set(collection) != expected:
                raise ValueError("Migration collection fields are invalid.")
            scope = collection["principal_scope"]
            collection_id = collection["collection_id"]
            title = collection["title"]
            revision = collection["source_revision"]
            raw = collection["raw_reference"]
            members = collection["member_provider_item_ids"]
            if (
                not isinstance(scope, str) or scope not in mapping_scopes
                or not isinstance(collection_id, str) or not collection_id.strip() or len(collection_id) > 256
                or not isinstance(title, str) or not title.strip() or len(title) > 1000
                or not isinstance(revision, str) or not re.fullmatch(r"[0-9a-f]{64}", revision)
                or not isinstance(raw, dict)
                or any(not isinstance(key, str) or key.casefold() in {"path", "mediasources", "externalurls"}
                       for key in raw)
                or not isinstance(members, (list, tuple)) or len(members) > 100_000
                or any(not isinstance(member, str) or not member or len(member) > 256 for member in members)
                or len(set(members)) != len(members)
            ):
                raise ValueError("Migration collection identity or membership is invalid.")
            key = (scope, collection_id)
            if key in collection_keys:
                raise ValueError("Migration import repeats a collection within one viewer scope.")
            collection_keys.add(key)
            if any(("jellyfin", scope, member) not in item_ids for member in members):
                raise ValueError("Every collection member must match an imported catalog item.")
            membership_count += len(members)
            normalized_collections.append((
                scope, collection_id, title, revision,
                json.dumps(raw, sort_keys=True, separators=(",", ":")), tuple(members),
            ))
        image_extensions = {
            "image/jpeg": "jpg", "image/png": "png", "image/webp": "webp", "image/gif": "gif",
        }
        normalized_artworks: list[tuple[str, str, str, str, int, str, str, int, str]] = []
        artwork_keys: set[tuple[str, str, str, int]] = set()
        artwork_bytes = 0
        if len(imported_artworks) > 100_000:
            raise ValueError("Migration artwork inventory exceeds its supported bound.")
        for artwork in imported_artworks:
            expected = {
                "principal_scope", "entity_type", "entity_id", "image_type", "image_index",
                "relative_path", "content_type", "size_bytes", "sha256",
            }
            if set(artwork) != expected:
                raise ValueError("Migration artwork fields are invalid.")
            scope, entity_type = artwork["principal_scope"], artwork["entity_type"]
            entity_id, image_type, image_index = artwork["entity_id"], artwork["image_type"], artwork["image_index"]
            relative, content_type = artwork["relative_path"], artwork["content_type"]
            size, digest = artwork["size_bytes"], artwork["sha256"]
            if (
                not isinstance(scope, str) or scope not in mapping_scopes
                or not isinstance(entity_type, str) or entity_type not in {"item", "collection"}
                or not isinstance(entity_id, str) or not entity_id or len(entity_id) > 256
                or (entity_type == "item" and ("jellyfin", scope, entity_id) not in item_ids)
                or (entity_type == "collection" and (scope, entity_id) not in collection_keys)
                or not isinstance(image_type, str) or image_type not in {
                    "Primary", "Thumb", "Logo", "Art", "Banner", "Disc", "Box", "Backdrop",
                }
                or isinstance(image_index, bool) or not isinstance(image_index, int) or not 0 <= image_index <= 3
                or not isinstance(content_type, str) or content_type not in image_extensions
                or not isinstance(size, int) or isinstance(size, bool) or not 0 < size <= 8 * 1024 * 1024
                or not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest)
                or not isinstance(relative, str) or relative != f"{digest[:2]}/{digest}.{image_extensions[content_type]}"
            ):
                raise ValueError("Migration artwork identity or storage reference is invalid.")
            key = (scope, entity_type, entity_id, image_index, image_type)
            if key in artwork_keys:
                raise ValueError("Migration import repeats an artwork identity.")
            artwork_keys.add(key)
            artwork_bytes += size
            normalized_artworks.append((
                scope, entity_type, entity_id, image_type, image_index,
                relative, content_type, size, digest,
            ))
        now = datetime.now(timezone.utc).isoformat()
        try:
            with closing(self._connect()) as db:
                db.execute("BEGIN IMMEDIATE")
                if db.execute(
                    "SELECT 1 FROM media_migration_runs WHERE migration_id=?", (normalized_id,),
                ).fetchone():
                    raise CatalogError("Migration ID has already been recorded.")
                previous_shared_assets = db.execute(
                    "SELECT a.principal_scope,a.provider_item_id,a.content_sha256,p.media_type,p.provider_ids "
                    "FROM media_migration_assets AS a JOIN provider_media_items AS p "
                    "ON p.provider='jellyfin' AND p.principal_scope=a.principal_scope "
                    "AND p.provider_item_id=a.provider_item_id "
                    "WHERE a.provider='jellyfin' AND a.state='shared'",
                ).fetchall()
                db.execute(
                    "INSERT INTO media_migration_runs(migration_id,provider,manifest_sha256,created_at,"
                    "viewer_count,asset_count) VALUES (?,?,?,?,?,?)",
                    (normalized_id, "jellyfin", manifest_sha256, now, len(normalized_mappings), len(normalized_assets)),
                )
                db.execute("UPDATE media_migration_viewer_mappings SET state='stale' WHERE provider='jellyfin'")
                db.execute(
                    "UPDATE provider_media_items SET freshness='stale' WHERE provider='jellyfin' AND "
                    "principal_scope IN (SELECT principal_scope FROM media_migration_viewer_mappings "
                    "WHERE provider='jellyfin')",
                )
                db.execute(
                    "UPDATE media_sync_state SET state='revoked',error=NULL WHERE provider='jellyfin' AND "
                    "principal_scope IN (SELECT principal_scope FROM media_migration_viewer_mappings "
                    "WHERE provider='jellyfin')",
                )
                for provider, provider_user_id, ozma_user_id, scope, _library_access_json in normalized_mappings:
                    db.execute(
                        "INSERT INTO media_migration_viewer_mappings(provider,provider_user_id,ozma_user_id,"
                        "principal_scope,state,migration_id,updated_at) VALUES (?,?,?,?,?,?,?) "
                        "ON CONFLICT(provider,provider_user_id) DO UPDATE SET ozma_user_id=excluded.ozma_user_id,"
                        "principal_scope=excluded.principal_scope,state='current',migration_id=excluded.migration_id,"
                        "updated_at=excluded.updated_at",
                        (provider, provider_user_id, ozma_user_id, scope, "current", normalized_id, now),
                    )
                for scope in mapping_scopes:
                    db.execute(
                        "UPDATE provider_media_items SET freshness='stale' "
                        "WHERE provider='jellyfin' AND principal_scope=?", (scope,),
                    )
                imported_progress = 0
                reconciled_progress = 0
                for item in normalized_items:
                    scope = item["principal_scope"]
                    item_id = item["provider_item_id"]
                    db.execute(
                        "INSERT INTO provider_media_items(provider,principal_scope,provider_item_id,title,"
                        "title_key,media_type,release_year,provider_ids,raw_reference,source_revision,observed_at,"
                        "freshness) VALUES ('jellyfin',?,?,?,?,?,?,?,?,?,?,'fresh') "
                        "ON CONFLICT(provider,principal_scope,provider_item_id) DO UPDATE SET "
                        "title=excluded.title,title_key=excluded.title_key,media_type=excluded.media_type,"
                        "release_year=excluded.release_year,provider_ids=excluded.provider_ids,"
                        "raw_reference=excluded.raw_reference,source_revision=excluded.source_revision,"
                        "observed_at=excluded.observed_at,freshness='fresh'",
                        (scope, item_id, item["title"], _title_key(item["title"]), item["media_type"],
                         item["release_year"], json.dumps(item["provider_ids"], sort_keys=True),
                         json.dumps(item["raw_reference"], sort_keys=True), item["source_revision"],
                         item["observed_at"]),
                    )
                    provider_data = item["raw_reference"].get("UserData")
                    duration_ticks = item["raw_reference"].get("RunTimeTicks")
                    if not isinstance(provider_data, dict) or not isinstance(duration_ticks, int) or isinstance(duration_ticks, bool):
                        continue
                    duration_ms = duration_ticks // 10_000
                    position_ticks = provider_data.get("PlaybackPositionTicks", 0)
                    played = provider_data.get("Played") is True
                    if (
                        not isinstance(position_ticks, int) or isinstance(position_ticks, bool)
                        or position_ticks < 0 or duration_ms < 1_000
                        or duration_ms > 24 * 60 * 60 * 1000
                        or (not played and position_ticks == 0)
                    ):
                        continue
                    identity = project_media_identity(
                        "jellyfin", item_id, item["media_type"], item["provider_ids"],
                    )
                    if identity is None:
                        continue
                    position_ms = duration_ms if played else min(position_ticks // 10_000, duration_ms)
                    db.execute(
                        "INSERT OR IGNORE INTO media_playback_progress(principal_scope,work_id,edition_id,"
                        "position_ms,duration_ms,watched,updated_at) VALUES (?,?,?,?,?,?,?)",
                        (scope, identity["work_id"], identity["edition_id"], position_ms, duration_ms,
                         int(position_ms >= duration_ms * 0.9), now),
                    )
                    if db.execute("SELECT changes()").fetchone()[0]:
                        imported_progress += 1
                catalog_by_key = {
                    (item["principal_scope"], item["provider_item_id"]): item
                    for item in normalized_items
                }
                previous_by_hash: dict[tuple[str, str], list[tuple[str, str, str, str]]] = {}
                for old_scope, old_item_id, old_digest, old_type, old_provider_ids_json in previous_shared_assets:
                    old_identity = project_media_identity(
                        "jellyfin", old_item_id, old_type,
                        json.loads(old_provider_ids_json),
                    )
                    if old_identity is None:
                        continue
                    previous_by_hash.setdefault((old_scope, old_digest), []).append((
                        old_item_id, old_identity["work_id"], old_identity["edition_id"], old_type,
                    ))
                incoming_assets_by_hash: dict[tuple[str, str, str], list[str]] = {}
                for _provider, scope, item_id, _root_id, _relative, _size, _revision, digest in normalized_assets:
                    current_item = catalog_by_key.get((scope, item_id))
                    if current_item is None:
                        continue
                    current_identity = project_media_identity(
                        "jellyfin", item_id, current_item["media_type"], current_item["provider_ids"],
                    )
                    if current_identity is None:
                        continue
                    incoming_assets_by_hash.setdefault(
                        (scope, digest, current_identity["work_id"]), [],
                    ).append(item_id)
                for _provider, scope, item_id, _root_id, _relative, _size, _revision, digest in normalized_assets:
                    current_item = catalog_by_key.get((scope, item_id))
                    if current_item is None:
                        continue
                    current_identity = project_media_identity(
                        "jellyfin", item_id, current_item["media_type"], current_item["provider_ids"],
                    )
                    if current_identity is None:
                        continue
                    hash_key = (scope, digest)
                    work_key = (scope, digest, current_identity["work_id"])
                    if len(incoming_assets_by_hash.get(work_key, ())) != 1:
                        continue
                    prior_matches = [row for row in previous_by_hash.get(hash_key, ())
                                     if row[0] != item_id and row[1] == current_identity["work_id"]
                                     and row[3] == current_item["media_type"]]
                    # A byte-identical file under the same stable work identity
                    # is sufficient to carry resume state to a replacement
                    # Jellyfin item ID. Multiple possible predecessors remain
                    # ambiguous and do not transfer progress.
                    if len(prior_matches) != 1:
                        continue
                    _old_item_id, old_work_id, old_edition_id, _old_type = prior_matches[0]
                    progress_row = db.execute(
                        "SELECT position_ms,duration_ms,watched,updated_at FROM media_playback_progress "
                        "WHERE principal_scope=? AND work_id=? AND edition_id=?",
                        (scope, old_work_id, old_edition_id),
                    ).fetchone()
                    if progress_row is None:
                        continue
                    db.execute(
                        "INSERT OR IGNORE INTO media_playback_progress "
                        "(principal_scope,work_id,edition_id,position_ms,duration_ms,watched,updated_at) "
                        "VALUES (?,?,?,?,?,?,?)",
                        (scope, current_identity["work_id"], current_identity["edition_id"], *progress_row),
                    )
                    if db.execute("SELECT changes()").fetchone()[0]:
                        reconciled_progress += 1
                for scope in mapping_scopes:
                    db.execute(
                        "INSERT INTO media_scope_revisions(principal_scope,revision) VALUES (?,1) "
                        "ON CONFLICT(principal_scope) DO UPDATE SET revision=revision+1", (scope,),
                    )
                    db.execute(
                        "INSERT INTO media_sync_state(provider,principal_scope,cursor,completed_at,last_full_scan_at,"
                        "last_full_scan_started_at,checked_at,state,error,snapshot_revision) "
                        "VALUES ('jellyfin',?,NULL,?,?,?,?,'complete',NULL,1) "
                        "ON CONFLICT(provider,principal_scope) DO UPDATE SET cursor=NULL,completed_at=excluded.completed_at,"
                        "last_full_scan_at=excluded.last_full_scan_at,"
                        "last_full_scan_started_at=excluded.last_full_scan_started_at,"
                        "checked_at=excluded.checked_at,state='complete',"
                        "error=NULL,snapshot_revision=media_sync_state.snapshot_revision+1",
                        (scope, now, now, now, now),
                    )
                db.execute("UPDATE media_migration_assets SET state='stale' WHERE provider='jellyfin'")
                db.execute("UPDATE media_migration_roots SET state='stale' WHERE provider='jellyfin'")
                db.execute("UPDATE media_migration_collections SET state='stale' WHERE provider='jellyfin'")
                db.execute("UPDATE media_migration_library_access SET state='stale' WHERE provider='jellyfin'")
                for scope, enable_all, access_json in normalized_library_access:
                    db.execute(
                        "INSERT INTO media_migration_library_access(provider,principal_scope,enable_all_folders,"
                        "policy_json,state,migration_id,observed_at) VALUES ('jellyfin',?,?,?,'current',?,?) "
                        "ON CONFLICT(provider,principal_scope) DO UPDATE SET enable_all_folders=excluded.enable_all_folders,"
                        "policy_json=excluded.policy_json,state='current',"
                        "migration_id=excluded.migration_id,observed_at=excluded.observed_at",
                        (scope, int(enable_all), access_json, normalized_id, now),
                    )
                for scope, root_id, local_root in normalized_roots:
                    db.execute(
                        "INSERT INTO media_migration_roots(provider,principal_scope,root_id,local_root,state,"
                        "migration_id,updated_at) VALUES ('jellyfin',?,?,?,'current',?,?) "
                        "ON CONFLICT(provider,principal_scope,root_id) DO UPDATE SET local_root=excluded.local_root,"
                        "state='current',migration_id=excluded.migration_id,updated_at=excluded.updated_at",
                        (scope, root_id, local_root, normalized_id, now),
                    )
                for provider, scope, item_id, root_id, relative, size, revision, content_sha256 in normalized_assets:
                    db.execute(
                        "INSERT INTO media_migration_assets(provider,principal_scope,provider_item_id,root_id,"
                        "relative_path,size_bytes,source_revision,content_sha256,state,migration_id,observed_at) "
                        "VALUES (?,?,?,?,?,?,?,?,'shared',?,?) ON CONFLICT(provider,principal_scope,provider_item_id) "
                        "DO UPDATE SET root_id=excluded.root_id,relative_path=excluded.relative_path,"
                        "size_bytes=excluded.size_bytes,source_revision=excluded.source_revision,"
                        "content_sha256=excluded.content_sha256,state='shared',"
                        "migration_id=excluded.migration_id,observed_at=excluded.observed_at",
                        (provider, scope, item_id, root_id, relative, size, revision, content_sha256, normalized_id, now),
                    )
                for scope, collection_id, title, revision, raw_json, members in normalized_collections:
                    db.execute(
                        "INSERT INTO media_migration_collections(provider,principal_scope,collection_id,title,"
                        "source_revision,raw_reference,state,migration_id,observed_at) "
                        "VALUES ('jellyfin',?,?,?,?,?,'current',?,?) "
                        "ON CONFLICT(provider,principal_scope,collection_id) DO UPDATE SET title=excluded.title,"
                        "source_revision=excluded.source_revision,raw_reference=excluded.raw_reference,state='current',"
                        "migration_id=excluded.migration_id,observed_at=excluded.observed_at",
                        (scope, collection_id, title, revision, raw_json, normalized_id, now),
                    )
                    db.execute(
                        "DELETE FROM media_migration_collection_items WHERE provider='jellyfin' "
                        "AND principal_scope=? AND collection_id=?", (scope, collection_id),
                    )
                    for position, member_id in enumerate(members):
                        db.execute(
                            "INSERT INTO media_migration_collection_items(provider,principal_scope,collection_id,"
                            "provider_item_id,position) VALUES ('jellyfin',?,?,?,?)",
                            (scope, collection_id, member_id, position),
                        )
                db.execute("UPDATE media_migration_artwork SET state='stale' WHERE provider='jellyfin'")
                for scope, entity_type, entity_id, image_type, image_index, relative, content_type, size, digest in normalized_artworks:
                    db.execute(
                        "INSERT INTO media_migration_artwork(provider,principal_scope,entity_type,entity_id,"
                        "image_type,image_index,relative_path,content_type,size_bytes,sha256,state,migration_id,"
                        "observed_at) VALUES ('jellyfin',?,?,?,?,?,?,?,?,?,'current',?,?) "
                        "ON CONFLICT(provider,principal_scope,entity_type,entity_id,image_type,image_index) "
                        "DO UPDATE SET relative_path=excluded.relative_path,content_type=excluded.content_type,"
                        "size_bytes=excluded.size_bytes,sha256=excluded.sha256,state='current',"
                        "migration_id=excluded.migration_id,observed_at=excluded.observed_at",
                        (scope, entity_type, entity_id, image_type, image_index, relative, content_type,
                         size, digest, normalized_id, now),
                    )
                db.commit()
        except CatalogError:
            raise
        except sqlite3.Error as exc:
            raise CatalogError("Migration adoption could not be persisted safely.") from exc
        return {
            "viewer_count": len(normalized_mappings), "catalog_item_count": len(normalized_items),
            "adopted_asset_count": len(normalized_assets), "progress_items_imported": imported_progress,
            "progress_items_reconciled": reconciled_progress,
            "collection_count": len(normalized_collections), "collection_membership_count": membership_count,
            "artwork_count": len(normalized_artworks), "artwork_bytes": artwork_bytes,
            "library_access_viewer_count": len(normalized_library_access),
        }

    def get_migration_artwork(
        self, principal_scope: str, entity_type: str, entity_id: str,
        image_type: str = "Primary", image_index: int = 0,
    ) -> dict[str, Any] | None:
        """Return metadata for one current viewer-scoped imported artwork asset."""
        if (
            not isinstance(principal_scope, str) or not principal_scope.strip()
            or not isinstance(entity_type, str)
            or entity_type not in {"item", "collection"}
            or not isinstance(entity_id, str) or not entity_id.strip()
            or not isinstance(image_type, str) or image_type not in {
                "Primary", "Thumb", "Logo", "Art", "Banner", "Disc", "Box", "Backdrop",
            }
            or isinstance(image_index, bool) or not isinstance(image_index, int) or not 0 <= image_index <= 3
        ):
            raise ValueError("Migration artwork identity is invalid.")
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT relative_path,content_type,size_bytes,sha256,observed_at FROM media_migration_artwork "
                "WHERE provider='jellyfin' AND principal_scope=? AND entity_type=? AND entity_id=? "
                "AND image_type=? AND image_index=? AND state='current'",
                (principal_scope, entity_type, entity_id, image_type, image_index),
            ).fetchone()
        if row is None:
            return None
        return {
            "relative_path": row[0], "content_type": row[1], "size_bytes": row[2],
            "sha256": row[3], "observed_at": row[4],
        }

    def list_migration_artwork(self) -> list[dict[str, Any]]:
        """List current artwork references for private backup and recovery tools."""
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT principal_scope,entity_type,entity_id,image_type,image_index,relative_path,"
                "content_type,size_bytes,sha256,observed_at FROM media_migration_artwork "
                "WHERE provider='jellyfin' AND state='current' "
                "ORDER BY relative_path,principal_scope,entity_type,entity_id,image_type,image_index",
            ).fetchall()
        return [
            {
                "principal_scope": row[0], "entity_type": row[1], "entity_id": row[2],
                "image_type": row[3], "image_index": row[4], "relative_path": row[5],
                "content_type": row[6], "size_bytes": row[7], "sha256": row[8],
                "observed_at": row[9],
            }
            for row in rows
        ]

    def rebind_migration_root(
        self,
        principal_scope: str,
        root_id: str,
        new_local_root: str | Path,
    ) -> Path:
        """Rebind a restored root only after every adopted file verifies at its new location."""
        if not principal_scope.strip() or not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", root_id):
            raise ValueError("Migration root identity is invalid.")
        candidate = Path(new_local_root)
        try:
            info = candidate.lstat()
            if not stat.S_ISDIR(info.st_mode) or stat.S_ISLNK(info.st_mode):
                raise CatalogError("Replacement migration root must be a real directory.")
            new_root = candidate.resolve(strict=True)
        except OSError as exc:
            raise CatalogError("Replacement migration root is unavailable.") from exc

        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT provider,local_root FROM media_migration_roots "
                "WHERE principal_scope=? AND root_id=? AND state='current'",
                (principal_scope, root_id),
            ).fetchone()
            if row is None:
                raise CatalogError("Current migration root mapping was not found.")
            provider, old_root = row
            assets = db.execute(
                "SELECT relative_path,size_bytes,content_sha256 FROM media_migration_assets "
                "WHERE provider=? AND principal_scope=? AND root_id=? AND state='shared' "
                "ORDER BY relative_path",
                (provider, principal_scope, root_id),
            ).fetchall()
            if not assets:
                raise CatalogError("Migration root has no shared adopted files to verify.")
            for relative_value, expected_size, expected_hash in assets:
                relative = Path(relative_value)
                if relative.is_absolute() or ".." in relative.parts or "\\" in relative_value:
                    raise CatalogError("Stored migration relative path is invalid.")
                path = new_root
                for part in relative.parts:
                    path = path / part
                    try:
                        component = path.lstat()
                    except OSError as exc:
                        raise CatalogError("Replacement migration root is missing an adopted file.") from exc
                    if stat.S_ISLNK(component.st_mode):
                        raise CatalogError("Replacement migration path contains a symbolic link.")
                try:
                    resolved = path.resolve(strict=True)
                except OSError as exc:
                    raise CatalogError("Replacement migration root is missing an adopted file.") from exc
                if not resolved.is_relative_to(new_root):
                    raise CatalogError("Replacement migration path escapes its root.")
                file_stat, observed_hash = _stable_file_fingerprint(resolved, hash_content=True)
                if file_stat.st_size != expected_size or observed_hash != expected_hash:
                    raise CatalogError("Replacement migration file does not match its adopted identity.")
            try:
                db.execute("BEGIN IMMEDIATE")
                updated = db.execute(
                    "UPDATE media_migration_roots SET local_root=? "
                    "WHERE provider=? AND principal_scope=? AND root_id=? AND state='current' "
                    "AND local_root=?",
                    (str(new_root), provider, principal_scope, root_id, old_root),
                ).rowcount
                if updated != 1:
                    raise CatalogError("Migration root mapping changed during recovery.")
                db.commit()
            except (sqlite3.Error, CatalogError):
                db.rollback()
                raise
        return new_root

    def resolve_migration_adoption_path(
        self,
        principal_scope: str,
        provider: str,
        provider_item_id: str,
        *,
        allowed_roots: Iterable[str | Path],
    ) -> Path | None:
        """Resolve a fresh shared adoption through a configured root allowlist."""
        if not principal_scope.strip() or not provider.strip() or not provider_item_id.strip():
            raise ValueError("Migration adoption identity is invalid.")
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT root.local_root,asset.relative_path,asset.size_bytes,asset.content_sha256 "
                "FROM media_migration_assets AS asset JOIN media_migration_roots AS root "
                "ON root.provider=asset.provider AND root.principal_scope=asset.principal_scope "
                "AND root.root_id=asset.root_id WHERE asset.provider=? AND asset.principal_scope=? "
                "AND asset.provider_item_id=? AND asset.state='shared' AND root.state='current'",
                (provider, principal_scope, provider_item_id),
            ).fetchone()
        if row is None:
            return None
        root = Path(row[0])
        try:
            root_info = root.lstat()
            canonical_root = root.resolve(strict=True)
            if not stat.S_ISDIR(root_info.st_mode) or stat.S_ISLNK(root_info.st_mode):
                raise CatalogError("Adopted media root is not a real directory.")
            allowlist = {Path(value).resolve(strict=True) for value in allowed_roots}
            if canonical_root not in allowlist:
                raise CatalogError("Adopted media root is outside configured source roots.")
            relative = Path(row[1])
            if relative.is_absolute() or ".." in relative.parts or "\\" in row[1]:
                raise CatalogError("Adopted media relative path is invalid.")
            cursor = canonical_root
            for part in relative.parts:
                cursor = cursor / part
                info = cursor.lstat()
                if stat.S_ISLNK(info.st_mode):
                    raise CatalogError("Adopted media path contains a symbolic link.")
            canonical_path = cursor.resolve(strict=True)
            if not canonical_path.is_relative_to(canonical_root):
                raise CatalogError("Adopted media path escapes its configured root.")
            info = canonical_path.stat()
            if not stat.S_ISREG(info.st_mode) or info.st_size != row[2]:
                raise CatalogError("Adopted media file no longer matches its recorded identity.")
            return canonical_path
        except CatalogError:
            raise
        except (OSError, ValueError) as exc:
            raise CatalogError("Adopted media file is unavailable.") from exc

    def list_migration_adoptions(
        self, principal_scope: str, *, include_stale: bool = False, limit: int = 1000,
    ) -> tuple[dict[str, Any], ...]:
        """Read private root-relative adoption references for trusted runtime use."""
        if not principal_scope.strip() or not 1 <= limit <= 100_000:
            raise ValueError("Migration adoption scope or limit is invalid.")
        state_clause = "" if include_stale else "AND state='shared'"
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT provider,principal_scope,provider_item_id,root_id,relative_path,size_bytes,content_sha256,"
                "source_revision,state,migration_id,observed_at FROM media_migration_assets "
                "WHERE principal_scope=? " + state_clause + " ORDER BY provider,provider_item_id LIMIT ?",
                (principal_scope, limit + 1),
            ).fetchall()
        if len(rows) > limit:
            raise CatalogError("Migration adoption inventory exceeds the configured bound.")
        return tuple({
            "provider": row[0], "principal_scope": row[1], "provider_item_id": row[2],
            "root_id": row[3], "relative_path": row[4], "size_bytes": row[5],
            "content_sha256": row[6], "source_revision": row[7], "ownership": row[8],
            "migration_id": row[9], "observed_at": row[10], "retirement_eligible": False,
        } for row in rows)

    def list_migration_viewer_mappings(self, *, include_stale: bool = False) -> tuple[dict[str, str], ...]:
        """Read explicit imported account mappings for trusted operator/runtime use."""
        state_clause = "" if include_stale else "AND state='current'"
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT provider,provider_user_id,ozma_user_id,principal_scope,state,migration_id "
                "FROM media_migration_viewer_mappings WHERE provider='jellyfin' " + state_clause
                + " ORDER BY provider_user_id",
            ).fetchall()
        return tuple({
            "provider": row[0], "provider_user_id": row[1], "ozma_user_id": row[2],
            "principal_scope": row[3], "state": row[4], "migration_id": row[5],
        } for row in rows)

    def get_migration_library_access(
        self, principal_scope: str, *, include_stale: bool = False,
    ) -> dict[str, Any] | None:
        """Read the imported viewer's explicit Jellyfin folder grant policy."""
        if not isinstance(principal_scope, str) or not principal_scope.strip():
            raise ValueError("Migration library access scope is invalid.")
        state_clause = "" if include_stale else "AND state='current'"
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT enable_all_folders,policy_json,state,migration_id,observed_at "
                "FROM media_migration_library_access WHERE provider='jellyfin' AND principal_scope=? "
                + state_clause,
                (principal_scope,),
            ).fetchone()
        if row is None:
            return None
        access_payload = json.loads(row[1])
        if (
            not isinstance(access_payload, dict)
            or not isinstance(access_payload.get("enabled_folder_ids"), list)
            or any(not isinstance(folder_id, str) for folder_id in access_payload["enabled_folder_ids"])
            or access_payload.get("enable_all_folders") is not bool(row[0])
        ):
            raise CatalogError("Stored migration library access is malformed.")
        return {
            "provider": "jellyfin", "principal_scope": principal_scope,
            "enable_all_folders": bool(row[0]),
            "enabled_folder_ids": access_payload["enabled_folder_ids"],
            "state": row[2], "migration_id": row[3], "observed_at": row[4],
        }

    def list_migration_collections(
        self, principal_scope: str, *, include_stale: bool = False, limit: int = 1000,
        include_members: bool = True,
    ) -> tuple[dict[str, Any], ...]:
        """Read viewer-scoped imported collections and ordered catalog membership."""
        if not principal_scope.strip() or not 1 <= limit <= 10_000:
            raise ValueError("Migration collection scope or limit is invalid.")
        state_clause = "" if include_stale else "AND collection.state='current'"
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT collection.collection_id,collection.title,collection.source_revision,"
                "collection.raw_reference,collection.state,collection.migration_id,collection.observed_at "
                "FROM media_migration_collections AS collection WHERE collection.provider='jellyfin' "
                "AND collection.principal_scope=? " + state_clause
                + " ORDER BY collection.title COLLATE NOCASE,collection.collection_id LIMIT ?",
                (principal_scope, limit + 1),
            ).fetchall()
            if len(rows) > limit:
                raise CatalogError("Migration collection inventory exceeds the configured bound.")
            output = []
            for row in rows:
                if include_members:
                    member_rows = db.execute(
                        "SELECT provider_item_id FROM media_migration_collection_items "
                        "WHERE provider='jellyfin' AND principal_scope=? AND collection_id=? ORDER BY position",
                        (principal_scope, row[0]),
                    ).fetchall()
                    members = [member[0] for member in member_rows]
                    member_count = len(members)
                else:
                    member_count = db.execute(
                        "SELECT COUNT(*) FROM media_migration_collection_items "
                        "WHERE provider='jellyfin' AND principal_scope=? AND collection_id=?",
                        (principal_scope, row[0]),
                    ).fetchone()[0]
                    members = None
                output.append({
                    "provider": "jellyfin", "principal_scope": principal_scope,
                    "collection_id": row[0], "title": row[1], "source_revision": row[2],
                    "metadata": json.loads(row[3]), "member_count": member_count,
                    **({"member_provider_item_ids": members} if members is not None else {}),
                    "state": row[4], "migration_id": row[5], "observed_at": row[6],
                })
        return tuple(output)

    def get_migration_collection_page(
        self, principal_scope: str, collection_id: str, *, offset: int = 0, limit: int = 100,
    ) -> dict[str, Any] | None:
        """Read a bounded, viewer-scoped page of one imported collection."""
        if (
            not principal_scope.strip() or not collection_id.strip()
            or isinstance(offset, bool) or not isinstance(offset, int) or offset < 0
            or isinstance(limit, bool) or not isinstance(limit, int) or not 1 <= limit <= 1000
        ):
            raise ValueError("Migration collection page parameters are invalid.")
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT title,source_revision,raw_reference,state,migration_id,observed_at "
                "FROM media_migration_collections WHERE provider='jellyfin' AND principal_scope=? "
                "AND collection_id=? AND state='current'", (principal_scope, collection_id),
            ).fetchone()
            if row is None:
                return None
            count = db.execute(
                "SELECT COUNT(*) FROM media_migration_collection_items WHERE provider='jellyfin' "
                "AND principal_scope=? AND collection_id=?", (principal_scope, collection_id),
            ).fetchone()[0]
            members = db.execute(
                "SELECT membership.provider_item_id,item.provider,item.principal_scope,item.title,item.title_key,"
                "item.media_type,item.release_year,item.provider_ids,item.raw_reference,item.source_revision,"
                "item.observed_at,item.freshness,item.metadata_overrides,item.identity_review_namespace,"
                "item.identity_review_value,item.identity_review_source_revision,item.identity_reviewed_by,"
                "item.identity_reviewed_at "
                "FROM media_migration_collection_items AS membership LEFT JOIN provider_media_items AS item "
                "ON item.provider='jellyfin' AND item.principal_scope=membership.principal_scope "
                "AND item.provider_item_id=membership.provider_item_id WHERE membership.provider='jellyfin' "
                "AND membership.principal_scope=? AND membership.collection_id=? "
                "ORDER BY membership.position LIMIT ? OFFSET ?",
                (principal_scope, collection_id, limit, offset),
            ).fetchall()
        member_items = []
        for member in members:
            if member[1] is None:
                member_items.append({"provider_item_id": member[0]})
            else:
                member_items.append(self._row_to_item(member))
        return {
            "provider": "jellyfin", "principal_scope": principal_scope,
            "collection_id": collection_id, "title": row[0], "source_revision": row[1],
            "metadata": json.loads(row[2]), "state": row[3], "migration_id": row[4],
            "observed_at": row[5], "member_count": count,
            "member_provider_item_ids": [member[0] for member in members],
            "member_items": member_items,
            "offset": offset, "limit": limit,
        }

    @staticmethod
    def _initialize_schema(db: sqlite3.Connection) -> None:
        try:
            journal_mode = db.execute("PRAGMA journal_mode=WAL").fetchone()[0]
            if str(journal_mode).lower() != "wal":
                raise CatalogError("Catalog database could not enable concurrent WAL reads.")
            db.executescript("""
                CREATE TABLE IF NOT EXISTS provider_media_items (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    provider_item_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    title_key TEXT NOT NULL DEFAULT '',
                    media_type TEXT NOT NULL,
                    release_year INTEGER,
                    provider_ids TEXT NOT NULL,
                    raw_reference TEXT NOT NULL,
                    source_revision TEXT NOT NULL,
                    observed_at TEXT NOT NULL,
                    freshness TEXT NOT NULL CHECK(freshness IN ('fresh','stale','unknown')),
                    metadata_overrides TEXT NOT NULL DEFAULT '{}',
                    identity_review_namespace TEXT,
                    identity_review_value TEXT,
                    identity_review_source_revision TEXT,
                    identity_reviewed_by TEXT,
                    identity_reviewed_at TEXT,
                    PRIMARY KEY(provider, principal_scope, provider_item_id)
                );
                CREATE INDEX IF NOT EXISTS provider_media_title_idx
                    ON provider_media_items(principal_scope, title COLLATE NOCASE);
                CREATE TABLE IF NOT EXISTS media_sync_state (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    cursor TEXT,
                    completed_at TEXT,
                    last_full_scan_at TEXT,
                    last_full_scan_started_at TEXT,
                    checked_at TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN ('complete','incomplete','unavailable','revoked')),
                    error TEXT,
                    snapshot_revision INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY(provider, principal_scope)
                );
                CREATE TABLE IF NOT EXISTS media_offer_discovery_state (
                    principal_scope TEXT PRIMARY KEY,
                    catalog_revision INTEGER NOT NULL CHECK(catalog_revision >= 0),
                    after_provider_item_id TEXT,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS media_watchlist_entries (
                    principal_scope TEXT NOT NULL,
                    entry_id TEXT NOT NULL,
                    work_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    media_type TEXT,
                    created_at TEXT NOT NULL,
                    PRIMARY KEY(principal_scope, entry_id),
                    UNIQUE(principal_scope, work_id)
                );
                CREATE INDEX IF NOT EXISTS media_watchlist_order_idx
                    ON media_watchlist_entries(principal_scope, created_at, entry_id);
                CREATE TABLE IF NOT EXISTS media_scope_revisions (
                    principal_scope TEXT PRIMARY KEY,
                    revision INTEGER NOT NULL CHECK(revision >= 0)
                );
                CREATE TABLE IF NOT EXISTS media_index_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS media_migration_runs (
                    migration_id TEXT PRIMARY KEY,
                    provider TEXT NOT NULL,
                    manifest_sha256 TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    viewer_count INTEGER NOT NULL CHECK(viewer_count > 0),
                    asset_count INTEGER NOT NULL CHECK(asset_count >= 0)
                );
                CREATE TABLE IF NOT EXISTS media_migration_viewer_mappings (
                    provider TEXT NOT NULL,
                    provider_user_id TEXT NOT NULL,
                    ozma_user_id TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN ('current','stale')),
                    migration_id TEXT NOT NULL REFERENCES media_migration_runs(migration_id),
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY(provider,provider_user_id)
                );
                CREATE TABLE IF NOT EXISTS media_migration_library_access (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    enable_all_folders INTEGER NOT NULL CHECK(enable_all_folders IN (0,1)),
                    policy_json TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN ('current','stale')),
                    migration_id TEXT NOT NULL REFERENCES media_migration_runs(migration_id),
                    observed_at TEXT NOT NULL,
                    PRIMARY KEY(provider,principal_scope)
                );
                CREATE TABLE IF NOT EXISTS media_migration_assets (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    provider_item_id TEXT NOT NULL,
                    root_id TEXT NOT NULL,
                    relative_path TEXT NOT NULL,
                    size_bytes INTEGER NOT NULL CHECK(size_bytes > 0),
                    source_revision TEXT NOT NULL,
                    content_sha256 TEXT NOT NULL CHECK(length(content_sha256)=64),
                    state TEXT NOT NULL CHECK(state IN ('shared','stale')),
                    migration_id TEXT NOT NULL REFERENCES media_migration_runs(migration_id),
                    observed_at TEXT NOT NULL,
                    PRIMARY KEY(provider,principal_scope,provider_item_id)
                );
                CREATE TABLE IF NOT EXISTS media_migration_roots (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    root_id TEXT NOT NULL,
                    local_root TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN ('current','stale')),
                    migration_id TEXT NOT NULL REFERENCES media_migration_runs(migration_id),
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY(provider,principal_scope,root_id)
                );
                CREATE TABLE IF NOT EXISTS media_migration_collections (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    collection_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    source_revision TEXT NOT NULL,
                    raw_reference TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN ('current','stale')),
                    migration_id TEXT NOT NULL REFERENCES media_migration_runs(migration_id),
                    observed_at TEXT NOT NULL,
                    PRIMARY KEY(provider,principal_scope,collection_id)
                );
                CREATE INDEX IF NOT EXISTS media_migration_collections_scope_idx
                    ON media_migration_collections(principal_scope,state,title);
                CREATE TABLE IF NOT EXISTS media_migration_collection_items (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    collection_id TEXT NOT NULL,
                    provider_item_id TEXT NOT NULL,
                    position INTEGER NOT NULL CHECK(position >= 0),
                    PRIMARY KEY(provider,principal_scope,collection_id,provider_item_id),
                    FOREIGN KEY(provider,principal_scope,collection_id)
                        REFERENCES media_migration_collections(provider,principal_scope,collection_id)
                        ON DELETE CASCADE
                );
                CREATE TABLE IF NOT EXISTS media_migration_artwork (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    entity_type TEXT NOT NULL CHECK(entity_type IN ('item','collection')),
                    entity_id TEXT NOT NULL,
                    image_type TEXT NOT NULL,
                    image_index INTEGER NOT NULL CHECK(image_index BETWEEN 0 AND 3),
                    relative_path TEXT NOT NULL,
                    content_type TEXT NOT NULL CHECK(content_type IN ('image/jpeg','image/png','image/webp','image/gif')),
                    size_bytes INTEGER NOT NULL CHECK(size_bytes BETWEEN 1 AND 8388608),
                    sha256 TEXT NOT NULL CHECK(length(sha256)=64),
                    state TEXT NOT NULL CHECK(state IN ('current','stale')),
                    migration_id TEXT NOT NULL REFERENCES media_migration_runs(migration_id),
                    observed_at TEXT NOT NULL,
                    PRIMARY KEY(provider,principal_scope,entity_type,entity_id,image_type,image_index)
                );
                CREATE INDEX IF NOT EXISTS media_migration_artwork_scope_idx
                    ON media_migration_artwork(principal_scope,state,entity_type,entity_id);
                CREATE INDEX IF NOT EXISTS media_migration_assets_scope_idx
                    ON media_migration_assets(principal_scope,state,provider_item_id);
                CREATE TABLE IF NOT EXISTS media_scan_generations (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    generation_id TEXT NOT NULL,
                    expected_count INTEGER NOT NULL CHECK(expected_count >= 0),
                    started_at TEXT NOT NULL,
                    PRIMARY KEY(provider, principal_scope, generation_id)
                );
                CREATE TABLE IF NOT EXISTS media_scan_items (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    generation_id TEXT NOT NULL,
                    provider_item_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    title_key TEXT NOT NULL,
                    media_type TEXT NOT NULL,
                    release_year INTEGER,
                    provider_ids TEXT NOT NULL,
                    raw_reference TEXT NOT NULL,
                    source_revision TEXT NOT NULL,
                    observed_at TEXT NOT NULL,
                    PRIMARY KEY(provider, principal_scope, generation_id, provider_item_id),
                    FOREIGN KEY(provider, principal_scope, generation_id)
                        REFERENCES media_scan_generations(provider, principal_scope, generation_id)
                        ON DELETE CASCADE
                );
                CREATE TABLE IF NOT EXISTS media_delivery_offers (
                    principal_scope TEXT NOT NULL,
                    offer_id TEXT NOT NULL,
                    work_id TEXT NOT NULL,
                    observed_at TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    PRIMARY KEY(principal_scope, offer_id)
                );
                CREATE INDEX IF NOT EXISTS media_delivery_work_idx
                    ON media_delivery_offers(principal_scope, work_id, observed_at);
                CREATE TABLE IF NOT EXISTS media_offer_grants (
                    principal_scope TEXT NOT NULL,
                    grant_id TEXT NOT NULL,
                    offer_id TEXT NOT NULL,
                    permissions TEXT NOT NULL,
                    valid_from TEXT,
                    valid_until TEXT,
                    revoked_at TEXT,
                    PRIMARY KEY(principal_scope, grant_id),
                    FOREIGN KEY(principal_scope, offer_id)
                        REFERENCES media_delivery_offers(principal_scope, offer_id)
                        ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS media_offer_grant_lookup_idx
                    ON media_offer_grants(principal_scope, offer_id);
                CREATE TABLE IF NOT EXISTS media_placement_jobs (
                    job_id TEXT PRIMARY KEY,
                    idempotency_key TEXT NOT NULL UNIQUE,
                    principal_scope TEXT NOT NULL,
                    work_id TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN ('planned','copying','copied','verified','evicting','evicted','failed','cancelled')),
                    updated_at TEXT NOT NULL,
                    payload TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS media_placement_scope_state_idx
                    ON media_placement_jobs(principal_scope, state, updated_at);
                CREATE TABLE IF NOT EXISTS media_placement_policies (
                    principal_scope TEXT NOT NULL,
                    policy_id TEXT NOT NULL,
                    revision INTEGER NOT NULL CHECK(revision >= 1),
                    updated_at TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    PRIMARY KEY(principal_scope,policy_id)
                );
                CREATE TABLE IF NOT EXISTS media_optimization_jobs (
                    job_id TEXT PRIMARY KEY,
                    idempotency_key TEXT NOT NULL UNIQUE,
                    principal_scope TEXT NOT NULL,
                    work_id TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN (
                        'planned','running','qualified','published','skipped',
                        'rejected','failed','cancelled'
                    )),
                    cancel_requested INTEGER NOT NULL DEFAULT 0 CHECK(cancel_requested IN (0,1)),
                    updated_at TEXT NOT NULL,
                    payload TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS media_optimization_scope_state_idx
                    ON media_optimization_jobs(principal_scope,state,updated_at);
                CREATE TABLE IF NOT EXISTS media_optimization_policies (
                    principal_scope TEXT NOT NULL,
                    policy_id TEXT NOT NULL,
                    revision INTEGER NOT NULL CHECK(revision >= 1),
                    updated_at TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    PRIMARY KEY(principal_scope,policy_id)
                );
                CREATE TABLE IF NOT EXISTS media_optimization_reservations (
                    job_id TEXT PRIMARY KEY,
                    destination_root TEXT NOT NULL,
                    reserved_bytes INTEGER NOT NULL CHECK(reserved_bytes >= 0),
                    state TEXT NOT NULL CHECK(state IN ('reserved','committed')),
                    created_at TEXT NOT NULL,
                    FOREIGN KEY(job_id) REFERENCES media_optimization_jobs(job_id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS media_optimization_reservation_capacity_idx
                    ON media_optimization_reservations(destination_root,state);
                CREATE TABLE IF NOT EXISTS media_hls_sessions (
                    session_id TEXT PRIMARY KEY,
                    principal_scope TEXT NOT NULL,
                    offer_id TEXT NOT NULL,
                    grant_id TEXT NOT NULL,
                    offer_payload TEXT NOT NULL,
                    package_root TEXT NOT NULL,
                    source_sha256 TEXT NOT NULL,
                    source_revision TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN ('building','ready')),
                    reserved_bytes INTEGER NOT NULL CHECK(reserved_bytes > 0),
                    total_bytes INTEGER NOT NULL DEFAULT 0 CHECK(total_bytes >= 0),
                    audio_stream_index INTEGER,
                    audio_language TEXT,
                    subtitle_stream_index INTEGER,
                    subtitle_language TEXT,
                    subtitle_kind TEXT,
                    created_at TEXT NOT NULL,
                    expires_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS media_hls_scope_expiry_idx
                    ON media_hls_sessions(principal_scope,state,expires_at);
                CREATE TABLE IF NOT EXISTS media_playback_progress (
                    principal_scope TEXT NOT NULL,
                    work_id TEXT NOT NULL,
                    edition_id TEXT NOT NULL,
                    position_ms INTEGER NOT NULL CHECK(position_ms >= 0),
                    duration_ms INTEGER NOT NULL CHECK(duration_ms > 0),
                    watched INTEGER NOT NULL CHECK(watched IN (0,1)),
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY(principal_scope,work_id,edition_id)
                );
                CREATE INDEX IF NOT EXISTS media_playback_progress_continue_idx
                    ON media_playback_progress(principal_scope,watched,updated_at DESC);
                CREATE TABLE IF NOT EXISTS media_placement_capacity (
                    destination_root TEXT PRIMARY KEY,
                    capacity_bytes INTEGER NOT NULL CHECK(capacity_bytes > 0),
                    minimum_free_bytes INTEGER NOT NULL CHECK(minimum_free_bytes >= 0),
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS media_placement_inventory (
                    destination_root TEXT PRIMARY KEY,
                    unmanaged_bytes INTEGER NOT NULL CHECK(unmanaged_bytes >= 0),
                    file_count INTEGER NOT NULL CHECK(file_count >= 0),
                    observed_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS media_tuner_reservations (
                    reservation_id TEXT PRIMARY KEY,
                    workflow_job_id TEXT NOT NULL UNIQUE,
                    tuner_id TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    start_utc TEXT NOT NULL,
                    end_utc TEXT NOT NULL,
                    retention_until TEXT,
                    state TEXT NOT NULL CHECK(state IN (
                        'scheduled','conflict','recording','completed','missed','cancelled'
                    )),
                    revision INTEGER NOT NULL CHECK(revision >= 0),
                    payload TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS media_tuner_reservation_time_idx
                    ON media_tuner_reservations(tuner_id,state,start_utc,end_utc);
                CREATE TABLE IF NOT EXISTS media_workflow_jobs (
                    job_id TEXT PRIMARY KEY,
                    idempotency_key TEXT NOT NULL UNIQUE,
                    principal_scope TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN (
                        'planned','running','partial','failed','cancelled','completed'
                    )),
                    revision INTEGER NOT NULL CHECK(revision >= 0),
                    updated_at TEXT NOT NULL,
                    payload TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS media_workflow_scope_state_idx
                    ON media_workflow_jobs(principal_scope,state,updated_at);
                CREATE TABLE IF NOT EXISTS media_workflow_worker_leases (
                    job_id TEXT PRIMARY KEY,
                    owner_id TEXT NOT NULL,
                    lease_until TEXT NOT NULL,
                    revision INTEGER NOT NULL CHECK(revision >= 0)
                );
                CREATE TABLE IF NOT EXISTS media_acquisition_records (
                    acquisition_id TEXT PRIMARY KEY,
                    idempotency_key TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    work_id TEXT NOT NULL,
                    provider TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN (
                        'submitting','accepted','queued','imported','playable','unknown','rejected'
                    )),
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    UNIQUE(principal_scope,idempotency_key)
                );
                CREATE INDEX IF NOT EXISTS media_acquisition_scope_work_idx
                    ON media_acquisition_records(principal_scope,work_id,updated_at);
            """)
            # Migrate older databases while holding a write lock so another
            # controller process cannot race the column checks.
            db.execute("BEGIN IMMEDIATE")
            item_columns = {row[1] for row in db.execute("PRAGMA table_info(provider_media_items)")}
            if "title_key" not in item_columns:
                db.execute("ALTER TABLE provider_media_items ADD COLUMN title_key TEXT NOT NULL DEFAULT ''")
            if "metadata_overrides" not in item_columns:
                db.execute(
                    "ALTER TABLE provider_media_items ADD COLUMN metadata_overrides TEXT NOT NULL DEFAULT '{}'"
                )
            for column in (
                "identity_review_namespace", "identity_review_value",
                "identity_review_source_revision", "identity_reviewed_by", "identity_reviewed_at",
            ):
                if column not in item_columns:
                    db.execute(f"ALTER TABLE provider_media_items ADD COLUMN {column} TEXT")
            db.execute(
                "CREATE INDEX IF NOT EXISTS provider_media_scope_type_fresh_idx "
                "ON provider_media_items(principal_scope,media_type,freshness,provider,provider_item_id)"
            )
            db.execute(
                "CREATE INDEX IF NOT EXISTS provider_media_reviewed_identity_idx "
                "ON provider_media_items(principal_scope,media_type,identity_review_namespace,"
                "identity_review_value,identity_review_source_revision)"
            )
            rows = db.execute(
                "SELECT provider,principal_scope,provider_item_id,title FROM provider_media_items "
                "WHERE title_key=''"
            ).fetchall()
            db.executemany(
                "UPDATE provider_media_items SET title_key=? WHERE provider=? AND principal_scope=? AND provider_item_id=?",
                [(_title_key(row[3]), row[0], row[1], row[2]) for row in rows],
            )
            sync_columns = {row[1] for row in db.execute("PRAGMA table_info(media_sync_state)")}
            if "snapshot_revision" not in sync_columns:
                db.execute("ALTER TABLE media_sync_state ADD COLUMN snapshot_revision INTEGER NOT NULL DEFAULT 0")
            if "last_full_scan_at" not in sync_columns:
                db.execute("ALTER TABLE media_sync_state ADD COLUMN last_full_scan_at TEXT")
            if "last_full_scan_started_at" not in sync_columns:
                db.execute("ALTER TABLE media_sync_state ADD COLUMN last_full_scan_started_at TEXT")
            db.execute(
                "UPDATE media_sync_state SET last_full_scan_started_at=last_full_scan_at "
                "WHERE last_full_scan_started_at IS NULL AND last_full_scan_at IS NOT NULL"
            )
            hls_columns = {row[1] for row in db.execute("PRAGMA table_info(media_hls_sessions)")}
            if "audio_stream_index" not in hls_columns:
                db.execute("ALTER TABLE media_hls_sessions ADD COLUMN audio_stream_index INTEGER")
            if "audio_language" not in hls_columns:
                db.execute("ALTER TABLE media_hls_sessions ADD COLUMN audio_language TEXT")
            if "subtitle_stream_index" not in hls_columns:
                db.execute("ALTER TABLE media_hls_sessions ADD COLUMN subtitle_stream_index INTEGER")
            if "subtitle_language" not in hls_columns:
                db.execute("ALTER TABLE media_hls_sessions ADD COLUMN subtitle_language TEXT")
            if "subtitle_kind" not in hls_columns:
                db.execute("ALTER TABLE media_hls_sessions ADD COLUMN subtitle_kind TEXT")
            optimization_columns = {
                row[1] for row in db.execute("PRAGMA table_info(media_optimization_jobs)")
            }
            if "cancel_requested" not in optimization_columns:
                db.execute(
                    "ALTER TABLE media_optimization_jobs ADD COLUMN "
                    "cancel_requested INTEGER NOT NULL DEFAULT 0 CHECK(cancel_requested IN (0,1))"
                )
            placement_schema = db.execute(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name='media_placement_jobs'"
            ).fetchone()
            if placement_schema is not None and any(
                state not in (placement_schema[0] or "")
                for state in ("'cancelled'", "'evicting'", "'evicted'")
            ):
                db.execute("DROP INDEX IF EXISTS media_placement_scope_state_idx")
                reservation_table = db.execute(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='media_placement_reservations'"
                ).fetchone() is not None
                if reservation_table:
                    db.execute("DROP INDEX IF EXISTS media_placement_reservation_capacity_idx")
                    db.execute(
                        "ALTER TABLE media_placement_reservations RENAME TO media_placement_reservations_old"
                    )
                db.execute("ALTER TABLE media_placement_jobs RENAME TO media_placement_jobs_old")
                db.execute("""
                    CREATE TABLE media_placement_jobs (
                        job_id TEXT PRIMARY KEY,
                        idempotency_key TEXT NOT NULL UNIQUE,
                        principal_scope TEXT NOT NULL,
                        work_id TEXT NOT NULL,
                        state TEXT NOT NULL CHECK(state IN ('planned','copying','copied','verified','evicting','evicted','failed','cancelled')),
                        updated_at TEXT NOT NULL,
                        payload TEXT NOT NULL
                    )
                """)
                db.execute("""
                    INSERT INTO media_placement_jobs
                        (job_id,idempotency_key,principal_scope,work_id,state,updated_at,payload)
                    SELECT job_id,idempotency_key,principal_scope,work_id,state,updated_at,payload
                    FROM media_placement_jobs_old
                """)
                if reservation_table:
                    db.execute("""
                        CREATE TABLE media_placement_reservations (
                            job_id TEXT PRIMARY KEY,
                            destination_root TEXT NOT NULL,
                            reserved_bytes INTEGER NOT NULL CHECK(reserved_bytes >= 0),
                            state TEXT NOT NULL CHECK(state IN ('reserved','committed')),
                            created_at TEXT NOT NULL,
                            FOREIGN KEY(job_id) REFERENCES media_placement_jobs(job_id) ON DELETE CASCADE
                        )
                    """)
                    db.execute("""
                        INSERT INTO media_placement_reservations
                            (job_id,destination_root,reserved_bytes,state,created_at)
                        SELECT job_id,destination_root,reserved_bytes,state,created_at
                        FROM media_placement_reservations_old
                    """)
                    db.execute("DROP TABLE media_placement_reservations_old")
                db.execute("DROP TABLE media_placement_jobs_old")
                db.execute("""
                    CREATE INDEX media_placement_scope_state_idx
                    ON media_placement_jobs(principal_scope,state,updated_at)
                """)
            db.execute("""
                CREATE TABLE IF NOT EXISTS media_placement_reservations (
                    job_id TEXT PRIMARY KEY,
                    destination_root TEXT NOT NULL,
                    reserved_bytes INTEGER NOT NULL CHECK(reserved_bytes >= 0),
                    state TEXT NOT NULL CHECK(state IN ('reserved','committed')),
                    created_at TEXT NOT NULL,
                    FOREIGN KEY(job_id) REFERENCES media_placement_jobs(job_id) ON DELETE CASCADE
                )
            """)
            db.execute("""
                CREATE INDEX IF NOT EXISTS media_placement_reservation_capacity_idx
                ON media_placement_reservations(destination_root,state)
            """)
            db.execute(
                "CREATE INDEX IF NOT EXISTS provider_media_keyset_ci_idx "
                "ON provider_media_items(principal_scope, title_key COLLATE NOCASE, provider, provider_item_id)"
            )
            old_indexes = {row[1] for row in db.execute("PRAGMA index_list(provider_media_items)")}
            for old_index in ("provider_media_keyset_idx", "provider_media_prefix_idx"):
                if old_index in old_indexes:
                    db.execute(f"DROP INDEX {old_index}")
            db.execute(
                "INSERT OR IGNORE INTO media_index_meta(key,value) VALUES('cursor_secret',?)",
                (secrets.token_hex(32),),
            )
            db.commit()
        except (OSError, sqlite3.Error) as exc:
            raise CatalogError("Catalog database schema could not be initialized.") from exc

    def begin_scan(
        self, provider: str, principal_scope: str, generation_id: str,
        expected_count: int, *, started_at: datetime | None = None,
    ) -> None:
        """Create an isolated full-scan generation without changing the live view."""
        if not provider.strip() or not principal_scope.strip() or not generation_id.strip():
            raise ValueError("Provider, principal scope, and generation ID are required.")
        if not 0 <= expected_count <= 1_000_000:
            raise ValueError("Full-scan expected count is outside the supported range.")
        now = started_at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Scan start time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            db.execute(
                "INSERT INTO media_scan_generations "
                "(provider,principal_scope,generation_id,expected_count,started_at) VALUES (?,?,?,?,?)",
                (provider, principal_scope, generation_id, expected_count,
                 now.astimezone(timezone.utc).isoformat()),
            )

    def stage_scan_page(
        self, provider: str, principal_scope: str, generation_id: str,
        items: Iterable[ProviderMediaItem],
    ) -> int:
        """Idempotently stage one page; staged observations are not searchable."""
        batch = tuple(items)
        if any(item.provider != provider or item.principal_scope != principal_scope for item in batch):
            raise ValueError("Every staged item must match the scan provider and principal scope.")
        keys = [item.provider_item_id for item in batch]
        if len(keys) != len(set(keys)):
            raise ValueError("A staged scan page cannot repeat an item identity.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            exists = db.execute(
                "SELECT 1 FROM media_scan_generations "
                "WHERE provider=? AND principal_scope=? AND generation_id=?",
                (provider, principal_scope, generation_id),
            ).fetchone()
            if exists is None:
                raise CatalogError("Full-scan generation is unavailable.")
            db.executemany("""
                INSERT INTO media_scan_items (
                    provider,principal_scope,generation_id,provider_item_id,title,title_key,media_type,
                    release_year,provider_ids,raw_reference,source_revision,observed_at
                ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)
                ON CONFLICT(provider,principal_scope,generation_id,provider_item_id) DO UPDATE SET
                    title=excluded.title, title_key=excluded.title_key, media_type=excluded.media_type,
                    release_year=excluded.release_year, provider_ids=excluded.provider_ids,
                    raw_reference=excluded.raw_reference, source_revision=excluded.source_revision,
                    observed_at=excluded.observed_at
            """, [(
                item.provider, item.principal_scope, generation_id, item.provider_item_id,
                item.title, _title_key(item.title), item.media_type, item.release_year,
                json.dumps(item.provider_ids or {}, sort_keys=True),
                json.dumps(item.raw_reference, sort_keys=True), item.source_revision, item.observed_at,
            ) for item in batch])
        return len(batch)

    def publish_scan(
        self, provider: str, principal_scope: str, generation_id: str, *,
        cursor: str | None, checked_at: datetime | None = None,
        verified_offers: Iterable[tuple[DeliveryOffer, OfferEvidence, OfferGrant]] = (),
    ) -> SyncResult:
        """Atomically publish a complete staged scan and its verified offers."""
        now = checked_at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Sync check time must include a timezone.")
        offers = tuple(verified_offers)
        offer_ids: set[str] = set()
        for offer, _evidence, _grant in offers:
            if offer.provider != provider or offer.principal_scope != principal_scope:
                raise ValueError("Every full-scan offer must match the scan provider and scope.")
            if offer.offer_id in offer_ids:
                raise ValueError("A full scan cannot publish duplicate offer identities.")
            offer_ids.add(offer.offer_id)
        checked = now.astimezone(timezone.utc).isoformat()
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            generation = db.execute(
                "SELECT expected_count,started_at FROM media_scan_generations "
                "WHERE provider=? AND principal_scope=? AND generation_id=?",
                (provider, principal_scope, generation_id),
            ).fetchone()
            if generation is None:
                raise CatalogError("Full-scan generation is unavailable.")
            expected_count, started_at = generation
            if checked < started_at:
                raise CatalogError("Full-scan check time predates its generation start.")
            current_snapshot = db.execute(
                "SELECT last_full_scan_started_at FROM media_sync_state "
                "WHERE provider=? AND principal_scope=?",
                (provider, principal_scope),
            ).fetchone()
            if (
                current_snapshot is not None
                and current_snapshot[0] is not None
                and started_at < current_snapshot[0]
            ):
                raise CatalogError("Full-scan generation was superseded by a newer snapshot.")
            (received,) = db.execute(
                "SELECT COUNT(*) FROM media_scan_items "
                "WHERE provider=? AND principal_scope=? AND generation_id=?",
                (provider, principal_scope, generation_id),
            ).fetchone()
            if received != expected_count:
                raise CatalogError("Full scan is incomplete or contains duplicate item identities.")
            db.execute("""
                INSERT INTO provider_media_items (
                    provider,principal_scope,provider_item_id,title,title_key,media_type,release_year,
                    provider_ids,raw_reference,source_revision,observed_at,freshness
                )
                SELECT provider,principal_scope,provider_item_id,title,title_key,media_type,release_year,
                    provider_ids,raw_reference,source_revision,observed_at,'fresh'
                FROM media_scan_items
                WHERE provider=? AND principal_scope=? AND generation_id=?
                ON CONFLICT(provider,principal_scope,provider_item_id) DO UPDATE SET
                    title=excluded.title, title_key=excluded.title_key, media_type=excluded.media_type,
                    release_year=excluded.release_year, provider_ids=excluded.provider_ids,
                    raw_reference=excluded.raw_reference, source_revision=excluded.source_revision,
                    observed_at=excluded.observed_at, freshness='fresh',
                    identity_review_namespace=CASE WHEN provider_media_items.source_revision=excluded.source_revision
                        THEN provider_media_items.identity_review_namespace ELSE NULL END,
                    identity_review_value=CASE WHEN provider_media_items.source_revision=excluded.source_revision
                        THEN provider_media_items.identity_review_value ELSE NULL END,
                    identity_review_source_revision=CASE WHEN provider_media_items.source_revision=excluded.source_revision
                        THEN provider_media_items.identity_review_source_revision ELSE NULL END,
                    identity_reviewed_by=CASE WHEN provider_media_items.source_revision=excluded.source_revision
                        THEN provider_media_items.identity_reviewed_by ELSE NULL END,
                    identity_reviewed_at=CASE WHEN provider_media_items.source_revision=excluded.source_revision
                        THEN provider_media_items.identity_reviewed_at ELSE NULL END
            """, (provider, principal_scope, generation_id))
            stale_marked = db.execute("""
                UPDATE provider_media_items SET freshness='stale'
                WHERE provider=? AND principal_scope=? AND freshness!='stale'
                  AND NOT EXISTS (
                    SELECT 1 FROM media_scan_items staged
                    WHERE staged.provider=provider_media_items.provider
                      AND staged.principal_scope=provider_media_items.principal_scope
                      AND staged.generation_id=?
                      AND staged.provider_item_id=provider_media_items.provider_item_id
                  )
            """, (provider, principal_scope, generation_id)).rowcount
            for offer, evidence, grant in offers:
                publication_time = max(
                    now.astimezone(timezone.utc),
                    offer.observed_at.astimezone(timezone.utc),
                )
                self._publish_verified_offer_in_transaction(
                    db, offer, evidence, grant, publication_time,
                )
            db.execute("""
                INSERT INTO media_sync_state (
                    provider,principal_scope,cursor,completed_at,last_full_scan_at,
                    last_full_scan_started_at,checked_at,state,error,snapshot_revision
                ) VALUES (?,?,?,?,?,?,?,'complete',NULL,1)
                ON CONFLICT(provider,principal_scope) DO UPDATE SET
                    cursor=excluded.cursor, completed_at=excluded.checked_at,
                    last_full_scan_at=excluded.checked_at,
                    last_full_scan_started_at=excluded.last_full_scan_started_at,
                    checked_at=excluded.checked_at, state='complete', error=NULL,
                    snapshot_revision=media_sync_state.snapshot_revision+1
            """, (
                provider, principal_scope, cursor, checked, checked,
                started_at, checked,
            ))
            db.execute("""
                INSERT INTO media_scope_revisions(principal_scope,revision) VALUES (?,1)
                ON CONFLICT(principal_scope) DO UPDATE SET revision=revision+1
            """, (principal_scope,))
            db.execute(
                "DELETE FROM media_scan_generations "
                "WHERE provider=? AND principal_scope=? AND generation_id=?",
                (provider, principal_scope, generation_id),
            )
        return SyncResult(provider, principal_scope, received, stale_marked, True, True, cursor, checked)

    def discard_scan(self, provider: str, principal_scope: str, generation_id: str) -> None:
        """Remove an unpublished generation while preserving the live catalog."""
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            db.execute(
                "DELETE FROM media_scan_generations "
                "WHERE provider=? AND principal_scope=? AND generation_id=?",
                (provider, principal_scope, generation_id),
            )

    def cleanup_abandoned_scans(self, *, older_than: datetime) -> int:
        """Remove incomplete generations older than the caller's recovery horizon."""
        if older_than.tzinfo is None or older_than.utcoffset() is None:
            raise ValueError("Scan cleanup cutoff must include a timezone.")
        cutoff = older_than.astimezone(timezone.utc).isoformat()
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            return db.execute(
                "DELETE FROM media_scan_generations WHERE started_at < ?", (cutoff,),
            ).rowcount

    def sync(
        self,
        provider: str,
        principal_scope: str,
        items: Iterable[ProviderMediaItem],
        *,
        cursor: str | None,
        completed: bool,
        full_scan: bool = False,
        checked_at: datetime | None = None,
    ) -> SyncResult:
        """Apply one provider page; only complete full scans stale missing rows."""
        if not provider.strip() or not principal_scope.strip():
            raise ValueError("Provider and principal scope are required.")
        if full_scan and not completed:
            raise ValueError("An incomplete sync cannot be declared a complete full scan.")
        now = checked_at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Sync check time must include a timezone.")
        checked = now.astimezone(timezone.utc).isoformat()
        batch = tuple(items)
        if any(item.provider != provider or item.principal_scope != principal_scope for item in batch):
            raise ValueError("Every imported item must match the sync provider and principal scope.")
        keys = [(item.provider, item.principal_scope, item.provider_item_id) for item in batch]
        if len(keys) != len(set(keys)):
            raise ValueError("A provider sync page cannot repeat an item identity.")

        stale_marked = 0
        catalog_changed = full_scan
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            if completed and full_scan:
                current_snapshot = db.execute(
                    "SELECT last_full_scan_started_at FROM media_sync_state "
                    "WHERE provider=? AND principal_scope=?",
                    (provider, principal_scope),
                ).fetchone()
                if (
                    current_snapshot is not None
                    and current_snapshot[0] is not None
                    and checked < current_snapshot[0]
                ):
                    raise CatalogError("Full-scan observation predates the current snapshot.")
            for item in batch:
                provider_ids_json = json.dumps(item.provider_ids or {}, sort_keys=True)
                raw_reference_json = json.dumps(item.raw_reference, sort_keys=True)
                previous = db.execute(
                    "SELECT title,title_key,media_type,release_year,provider_ids,raw_reference,"
                    "source_revision,freshness FROM provider_media_items "
                    "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
                    (provider, principal_scope, item.provider_item_id),
                ).fetchone()
                observed_catalog_fields = (
                    item.title, _title_key(item.title), item.media_type, item.release_year,
                    provider_ids_json, raw_reference_json, item.source_revision,
                    CatalogFreshness.fresh.value,
                )
                if previous is None or tuple(previous) != observed_catalog_fields:
                    catalog_changed = True
                db.execute("""
                    INSERT INTO provider_media_items (
                        provider,principal_scope,provider_item_id,title,title_key,media_type,
                        release_year,provider_ids,raw_reference,source_revision,observed_at,freshness
                    ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)
                    ON CONFLICT(provider, principal_scope, provider_item_id) DO UPDATE SET
                        title=excluded.title, title_key=excluded.title_key, media_type=excluded.media_type,
                        release_year=excluded.release_year, provider_ids=excluded.provider_ids,
                        raw_reference=excluded.raw_reference, source_revision=excluded.source_revision,
                        observed_at=excluded.observed_at, freshness='fresh',
                        identity_review_namespace=CASE WHEN provider_media_items.source_revision=excluded.source_revision
                            THEN provider_media_items.identity_review_namespace ELSE NULL END,
                        identity_review_value=CASE WHEN provider_media_items.source_revision=excluded.source_revision
                            THEN provider_media_items.identity_review_value ELSE NULL END,
                        identity_review_source_revision=CASE WHEN provider_media_items.source_revision=excluded.source_revision
                            THEN provider_media_items.identity_review_source_revision ELSE NULL END,
                        identity_reviewed_by=CASE WHEN provider_media_items.source_revision=excluded.source_revision
                            THEN provider_media_items.identity_reviewed_by ELSE NULL END,
                        identity_reviewed_at=CASE WHEN provider_media_items.source_revision=excluded.source_revision
                            THEN provider_media_items.identity_reviewed_at ELSE NULL END
                """, (
                    item.provider, item.principal_scope, item.provider_item_id,
                    item.title, _title_key(item.title), item.media_type, item.release_year,
                    provider_ids_json, raw_reference_json, item.source_revision,
                    item.observed_at, CatalogFreshness.fresh.value,
                ))
            if full_scan:
                seen = {item.provider_item_id for item in batch}
                rows = db.execute(
                    "SELECT provider_item_id FROM provider_media_items "
                    "WHERE provider=? AND principal_scope=? AND freshness!='stale'",
                    (provider, principal_scope),
                ).fetchall()
                missing = [row[0] for row in rows if row[0] not in seen]
                if missing:
                    catalog_changed = True
                    db.executemany(
                        "UPDATE provider_media_items SET freshness='stale' "
                        "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
                        [(provider, principal_scope, item_id) for item_id in missing],
                    )
                    stale_marked = len(missing)
            state = "complete" if completed else "incomplete"
            db.execute("""
                INSERT INTO media_sync_state (
                    provider,principal_scope,cursor,completed_at,last_full_scan_at,
                    last_full_scan_started_at,checked_at,state,error,snapshot_revision
                ) VALUES (?,?,?,?,?,?,?,?,NULL,1)
                ON CONFLICT(provider, principal_scope) DO UPDATE SET
                    cursor=excluded.cursor, completed_at=CASE WHEN excluded.state='complete'
                        THEN excluded.checked_at ELSE media_sync_state.completed_at END,
                    last_full_scan_at=CASE WHEN ? THEN excluded.checked_at
                        ELSE media_sync_state.last_full_scan_at END,
                    last_full_scan_started_at=CASE WHEN ? THEN excluded.last_full_scan_started_at
                        ELSE media_sync_state.last_full_scan_started_at END,
                    checked_at=excluded.checked_at, state=excluded.state, error=NULL,
                    snapshot_revision=media_sync_state.snapshot_revision+?
            """, (provider, principal_scope, cursor, checked if completed else None,
                  checked if completed and full_scan else None,
                  checked if completed and full_scan else None, checked, state,
                  int(completed and full_scan), int(completed and full_scan),
                  int(catalog_changed)))
            if catalog_changed:
                db.execute("""
                    INSERT INTO media_scope_revisions(principal_scope,revision) VALUES (?,1)
                    ON CONFLICT(principal_scope) DO UPDATE SET revision=media_scope_revisions.revision+1
                """, (principal_scope,))
            else:
                db.execute(
                    "INSERT OR IGNORE INTO media_scope_revisions(principal_scope,revision) VALUES (?,1)",
                    (principal_scope,),
                )
        return SyncResult(provider, principal_scope, len(batch), stale_marked,
                          completed, full_scan, cursor, checked)

    def record_unavailable(
        self, provider: str, principal_scope: str, *, revoked: bool = False,
        checked_at: datetime | None = None,
    ) -> None:
        """Record failure without deleting rows or refreshing their evidence."""
        now = checked_at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Sync check time must include a timezone.")
        checked = now.astimezone(timezone.utc).isoformat()
        state = "revoked" if revoked else "unavailable"
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            db.execute(
                "UPDATE provider_media_items SET freshness='unknown' "
                "WHERE provider=? AND principal_scope=? AND freshness='fresh'",
                (provider, principal_scope),
            )
            db.execute("""
                INSERT INTO media_sync_state (
                    provider,principal_scope,cursor,completed_at,last_full_scan_at,checked_at,state,error,snapshot_revision
                ) VALUES (?,?,NULL,NULL,NULL,?,?,?,1)
                ON CONFLICT(provider, principal_scope) DO UPDATE SET
                    checked_at=excluded.checked_at, state=excluded.state,
                    error=excluded.error,
                    snapshot_revision=media_sync_state.snapshot_revision+1
            """, (provider, principal_scope, checked, state,
                  "credential_revoked" if revoked else "provider_unavailable"))
            db.execute("""
                INSERT INTO media_scope_revisions(principal_scope,revision) VALUES (?,1)
                ON CONFLICT(principal_scope) DO UPDATE SET revision=media_scope_revisions.revision+1
            """, (principal_scope,))

    def add_watchlist_entry(
        self, principal_scope: str, work_id: str, title: str,
        *, media_type: str | None = None, at: datetime | None = None,
    ) -> tuple[dict[str, Any], bool]:
        """Add a work by stable identity, never by matching title text."""
        scope, identity, display_title = principal_scope.strip(), work_id.strip(), title.strip()
        allowed_types = {"movie", "series", "episode", "album", "track", "book", "video", "podcast"}
        if (
            not scope or not identity or len(identity) > 256
            or not display_title or len(display_title) > 300
            or (media_type is not None and media_type not in allowed_types)
        ):
            raise ValueError("Watchlist scope, stable work identity, title, or media type is invalid.")
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Watchlist time must include a timezone.")
        created_at = now.astimezone(timezone.utc).isoformat()
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT entry_id,work_id,title,media_type,created_at FROM media_watchlist_entries "
                "WHERE principal_scope=? AND work_id=?", (scope, identity),
            ).fetchone()
            created = row is None
            if created:
                entry_id = secrets.token_hex(16)
                db.execute(
                    "INSERT INTO media_watchlist_entries "
                    "(principal_scope,entry_id,work_id,title,media_type,created_at) VALUES (?,?,?,?,?,?)",
                    (scope, entry_id, identity, display_title, media_type, created_at),
                )
                row = (entry_id, identity, display_title, media_type, created_at)
            return {
                "entry_id": row[0], "work_id": row[1], "title": row[2],
                "media_type": row[3], "created_at": row[4],
            }, created

    def list_watchlist_entries(
        self, principal_scope: str, *, limit: int = 100, offset: int = 0,
    ) -> list[dict[str, Any]]:
        """List only the supplied viewer scope's persisted entries."""
        if not principal_scope.strip() or not 1 <= limit <= 200 or not 0 <= offset <= 1_000_000:
            raise ValueError("Watchlist scope or page bounds are invalid.")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT entry_id,work_id,title,media_type,created_at FROM media_watchlist_entries "
                "WHERE principal_scope=? ORDER BY created_at,entry_id LIMIT ? OFFSET ?",
                (principal_scope, limit, offset),
            ).fetchall()
        return [
            {"entry_id": row[0], "work_id": row[1], "title": row[2],
             "media_type": row[3], "created_at": row[4]}
            for row in rows
        ]

    def remove_watchlist_entry(self, principal_scope: str, entry_id: str) -> bool:
        """Remove one entry only from the exact viewer scope."""
        if not principal_scope.strip() or not entry_id.strip():
            raise ValueError("Watchlist scope and entry identity are required.")
        with closing(self._connect()) as db, db:
            cursor = db.execute(
                "DELETE FROM media_watchlist_entries WHERE principal_scope=? AND entry_id=?",
                (principal_scope, entry_id),
            )
            return cursor.rowcount == 1

    def begin_acquisition(self, record: AcquisitionRecord) -> tuple[AcquisitionRecord, bool]:
        """Persist a request intent before its provider write, deduplicated by key."""
        if record.state != AcquisitionState.submitting:
            raise ValueError("A new acquisition must begin in submitting state.")
        payload = json.dumps(record.to_dict(), sort_keys=True, separators=(",", ":"))
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_acquisition_records "
                "WHERE principal_scope=? AND idempotency_key=?",
                (record.principal_scope, record.idempotency_key),
            ).fetchone()
            if row is not None:
                try:
                    existing = AcquisitionRecord.from_dict(json.loads(row[0]))
                except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                    raise CatalogError("Stored acquisition record is malformed.") from exc
                if (
                    existing.acquisition_id != record.acquisition_id
                    or existing.work_id != record.work_id
                    or existing.provider != record.provider
                ):
                    raise CatalogError("Acquisition idempotency key is bound to a different request.")
                return existing, False
            db.execute(
                "INSERT INTO media_acquisition_records "
                "(acquisition_id,idempotency_key,principal_scope,work_id,provider,state,created_at,updated_at,payload) "
                "VALUES (?,?,?,?,?,?,?,?,?)",
                (
                    record.acquisition_id, record.idempotency_key, record.principal_scope,
                    record.work_id, record.provider, record.state.value,
                    record.created_at.astimezone(timezone.utc).isoformat(),
                    record.updated_at.astimezone(timezone.utc).isoformat(), payload,
                ),
            )
            return record, True

    def transition_acquisition(
        self, acquisition_id: str, principal_scope: str, state: AcquisitionState,
        *, provider_request_id: str | None = None, evidence: str | None = None,
        at: datetime | None = None,
    ) -> AcquisitionRecord:
        """Advance observed provider state without changing local watch state."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Acquisition observation time must include a timezone.")
        if evidence is not None and len(evidence) > 1000:
            raise ValueError("Acquisition evidence exceeds the supported size.")
        if provider_request_id is not None and (
            not isinstance(provider_request_id, str)
            or not provider_request_id.strip() or len(provider_request_id) > 128
        ):
            raise ValueError("Provider request identity is invalid.")
        transitions = {
            AcquisitionState.submitting: {AcquisitionState.accepted, AcquisitionState.unknown, AcquisitionState.rejected},
            AcquisitionState.accepted: {
                AcquisitionState.accepted, AcquisitionState.queued,
                AcquisitionState.imported, AcquisitionState.playable,
            },
            AcquisitionState.queued: {
                AcquisitionState.queued, AcquisitionState.imported,
                AcquisitionState.playable, AcquisitionState.unknown,
            },
            AcquisitionState.imported: {AcquisitionState.imported, AcquisitionState.playable},
            AcquisitionState.playable: {AcquisitionState.playable},
            AcquisitionState.unknown: {
                AcquisitionState.accepted, AcquisitionState.queued,
                AcquisitionState.imported, AcquisitionState.playable,
                AcquisitionState.unknown, AcquisitionState.rejected,
            },
            AcquisitionState.rejected: set(),
        }
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_acquisition_records WHERE acquisition_id=? AND principal_scope=?",
                (acquisition_id, principal_scope),
            ).fetchone()
            if row is None:
                raise CatalogError("Acquisition record is unavailable.")
            try:
                current = AcquisitionRecord.from_dict(json.loads(row[0]))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored acquisition record is malformed.") from exc
            if now.astimezone(timezone.utc) < current.updated_at.astimezone(timezone.utc):
                raise CatalogError("Acquisition observation is older than the stored state.")
            if state not in transitions[current.state]:
                if state == current.state and provider_request_id in (None, current.provider_request_id):
                    return current
                raise CatalogError(
                    f"Acquisition cannot transition from {current.state.value} to {state.value}."
                )
            updated = replace(
                current, state=state,
                provider_request_id=provider_request_id or current.provider_request_id,
                evidence=evidence if evidence is not None else current.evidence,
                updated_at=now.astimezone(timezone.utc),
            )
            payload = json.dumps(updated.to_dict(), sort_keys=True, separators=(",", ":"))
            db.execute(
                "UPDATE media_acquisition_records SET state=?,updated_at=?,payload=? "
                "WHERE acquisition_id=? AND principal_scope=?",
                (updated.state.value, updated.updated_at.isoformat(), payload,
                 acquisition_id, principal_scope),
            )
            return updated

    def list_acquisitions(
        self, principal_scope: str, *, work_id: str | None = None, limit: int = 100,
    ) -> list[AcquisitionRecord]:
        """List persisted acquisition facts within one viewer scope."""
        if not principal_scope.strip() or not 1 <= limit <= 1000:
            raise ValueError("Acquisition scope or result limit is invalid.")
        clauses = ["principal_scope=?"]
        params: list[Any] = [principal_scope]
        if work_id is not None:
            if not work_id.strip():
                raise ValueError("Acquisition work identity cannot be empty.")
            clauses.append("work_id=?")
            params.append(work_id)
        params.append(limit)
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT payload FROM media_acquisition_records WHERE " + " AND ".join(clauses)
                + " ORDER BY updated_at DESC,acquisition_id LIMIT ?", params,
            ).fetchall()
        try:
            return [AcquisitionRecord.from_dict(json.loads(row[0])) for row in rows]
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored acquisition record is malformed.") from exc

    def put_delivery_offer(self, offer: DeliveryOffer) -> bool:
        """Persist one observed rendition without asserting authorization or bytes.

        Older observations for the same scoped offer cannot replace newer
        readiness or source-revision evidence.
        """
        payload = json.dumps(offer.to_dict(), sort_keys=True, separators=(",", ":"))
        with closing(self._connect()) as db, db:
            cursor = db.execute("""
                INSERT INTO media_delivery_offers
                    (principal_scope,offer_id,work_id,observed_at,payload)
                VALUES (?,?,?,?,?)
                ON CONFLICT(principal_scope,offer_id) DO UPDATE SET
                    work_id=excluded.work_id,
                    observed_at=excluded.observed_at,
                    payload=excluded.payload
                WHERE excluded.observed_at >= media_delivery_offers.observed_at
            """, (offer.principal_scope, offer.offer_id, offer.work_id,
                  offer.observed_at.astimezone(timezone.utc).isoformat(), payload))
            return cursor.rowcount == 1

    def get_delivery_offer(self, principal_scope: str, offer_id: str) -> DeliveryOffer | None:
        """Read one offer observation from its exact viewer scope."""
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT payload FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?",
                (principal_scope, offer_id),
            ).fetchone()
        if row is None:
            return None
        try:
            return DeliveryOffer.from_dict(json.loads(row[0]))
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored delivery offer is malformed.") from exc

    def _placement_source_grant_is_active(
        self, principal_scope: str, offer_id: str, *, at: datetime,
    ) -> bool:
        """Make cached placement authority no broader than its source grant."""
        with closing(self._connect()) as db:
            return self._placement_source_grant_is_active_in_db(
                db, principal_scope, offer_id, at=at,
            )

    @staticmethod
    def _placement_source_grant_is_active_in_db(
        db: sqlite3.Connection, principal_scope: str, offer_id: str, *, at: datetime,
    ) -> bool:
        if not offer_id.startswith("placement:"):
            return True
        job_id = offer_id.removeprefix("placement:")
        if not re.fullmatch(r"[0-9a-f]{32}", job_id):
            return False
        job_row = db.execute(
            "SELECT payload FROM media_placement_jobs WHERE job_id=?", (job_id,),
        ).fetchone()
        if job_row is None:
            return False
        try:
            job = PlacementJob.from_dict(json.loads(job_row[0]))
        except (TypeError, ValueError, KeyError, json.JSONDecodeError):
            return False
        if (
            job.state != PlacementJobState.verified or job.principal_scope != principal_scope
            or offer_id != f"placement:{job.job_id}" or job.source_grant_id is None
        ):
            return False
        source_row = db.execute(
            "SELECT payload FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?",
            (principal_scope, job.source_offer_id),
        ).fetchone()
        grant_row = db.execute(
            "SELECT permissions,valid_from,valid_until,revoked_at FROM media_offer_grants "
            "WHERE principal_scope=? AND grant_id=? AND offer_id=?",
            (principal_scope, job.source_grant_id, job.source_offer_id),
        ).fetchone()
        if source_row is None or grant_row is None:
            return False
        try:
            source_offer = DeliveryOffer.from_dict(json.loads(source_row[0]))
            source_grant = OfferGrant(
                grant_id=job.source_grant_id, offer_id=job.source_offer_id,
                principal_scope=principal_scope, permissions=frozenset(json.loads(grant_row[0])),
                valid_from=datetime.fromisoformat(grant_row[1]) if grant_row[1] else None,
                valid_until=datetime.fromisoformat(grant_row[2]) if grant_row[2] else None,
                revoked_at=datetime.fromisoformat(grant_row[3]) if grant_row[3] else None,
            )
        except (TypeError, ValueError, KeyError, json.JSONDecodeError):
            return False
        return source_grant.allows_playback(source_offer, principal_scope, at)

    def authorize_delivery_offer(
        self, principal_scope: str, offer_id: str, *, at: datetime | None = None,
        maximum_evidence_age: timedelta = timedelta(minutes=5),
    ) -> tuple[DeliveryOffer, OfferGrant] | None:
        """Revalidate one ready offer, its scoped catalog revision, and playback grant."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None or maximum_evidence_age <= timedelta(0):
            raise ValueError("Delivery authorization needs a timezone-aware time and positive evidence age.")
        with closing(self._connect()) as db:
            rows = db.execute("""
                SELECT o.payload,g.grant_id,g.permissions,g.valid_from,g.valid_until,g.revoked_at
                FROM media_delivery_offers o
                JOIN media_offer_grants g
                  ON g.principal_scope=o.principal_scope AND g.offer_id=o.offer_id
                WHERE o.principal_scope=? AND o.offer_id=?
                ORDER BY g.grant_id
            """, (principal_scope, offer_id)).fetchall()
        cutoff = now.astimezone(timezone.utc) - maximum_evidence_age
        try:
            for row in rows:
                offer = DeliveryOffer.from_dict(json.loads(row[0]))
                evidence = offer.verified_readiness_evidence
                with closing(self._connect()) as db:
                    catalog_item = db.execute(
                        "SELECT source_revision,freshness FROM provider_media_items "
                        "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
                        (offer.provider, principal_scope, offer.provider_item_id),
                    ).fetchone()
                if (
                    offer.readiness != OfferReadiness.ready
                    or offer.principal_scope != principal_scope
                    or evidence is None
                    or evidence.kind != OfferEvidenceKind.destination_readback
                    or evidence.source_revision != offer.source_revision
                    or evidence.provider_item_id != offer.provider_item_id
                    or evidence.content_sha256 is None
                    or evidence.destination_path_sha256 is None
                    or (
                        offer.provider != "ozma-local"
                        and offer.observed_at.astimezone(timezone.utc) < cutoff
                    )
                    or (
                        offer.provider != "ozma-local"
                        and evidence.observed_at.astimezone(timezone.utc) < cutoff
                    )
                    or catalog_item is None
                    or catalog_item[0] != offer.source_revision
                    or catalog_item[1] != CatalogFreshness.fresh.value
                ):
                    continue
                grant = OfferGrant(
                    grant_id=row[1], offer_id=offer.offer_id, principal_scope=principal_scope,
                    permissions=frozenset(json.loads(row[2])),
                    valid_from=datetime.fromisoformat(row[3]) if row[3] else None,
                    valid_until=datetime.fromisoformat(row[4]) if row[4] else None,
                    revoked_at=datetime.fromisoformat(row[5]) if row[5] else None,
                )
                if (
                    grant.allows_playback(offer, principal_scope, now)
                    and self._placement_source_grant_is_active(principal_scope, offer.offer_id, at=now)
                ):
                    return offer, grant
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored delivery offer or grant is malformed.") from exc
        return None

    def offer_grant_is_active(
        self, principal_scope: str, offer_id: str, grant_id: str, *,
        expected_offer: DeliveryOffer, at: datetime | None = None,
    ) -> bool:
        """Check grant lifetime/revocation while a response is streaming."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Delivery grant check time must include a timezone.")
        with closing(self._connect()) as db:
            row = db.execute("""
                SELECT o.payload,g.permissions,g.valid_from,g.valid_until,g.revoked_at
                FROM media_delivery_offers o
                JOIN media_offer_grants g
                  ON g.principal_scope=o.principal_scope AND g.offer_id=o.offer_id
                WHERE o.principal_scope=? AND o.offer_id=? AND g.grant_id=?
            """, (principal_scope, offer_id, grant_id)).fetchone()
        if row is None:
            return False
        try:
            offer = DeliveryOffer.from_dict(json.loads(row[0]))
            grant = OfferGrant(
                grant_id=grant_id, offer_id=offer_id, principal_scope=principal_scope,
                permissions=frozenset(json.loads(row[1])),
                valid_from=datetime.fromisoformat(row[2]) if row[2] else None,
                valid_until=datetime.fromisoformat(row[3]) if row[3] else None,
                revoked_at=datetime.fromisoformat(row[4]) if row[4] else None,
            )
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored delivery offer or grant is malformed.") from exc
        evidence = offer.verified_readiness_evidence
        with closing(self._connect()) as db:
            catalog_item = db.execute(
                "SELECT source_revision,freshness FROM provider_media_items "
                "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
                (offer.provider, principal_scope, offer.provider_item_id),
            ).fetchone()
        return bool(
            offer == expected_offer
            and offer.readiness == OfferReadiness.ready
            and evidence is not None
            and evidence.kind == OfferEvidenceKind.destination_readback
            and evidence.source_revision == offer.source_revision
            and catalog_item is not None
            and catalog_item[0] == offer.source_revision
            and catalog_item[1] == CatalogFreshness.fresh.value
            and grant.allows_playback(offer, principal_scope, now)
            and self._placement_source_grant_is_active(principal_scope, offer_id, at=now)
        )

    def reserve_hls_session(
        self, session_id: str, principal_scope: str, offer_id: str, grant_id: str,
        package_root: str | Path, *, expires_at: datetime,
        reserved_bytes: int = 8 * 1024**3, at: datetime | None = None,
        maximum_scope_sessions: int = 1, maximum_global_sessions: int = 4,
    ) -> HlsSessionRecord:
        """Reserve a bounded durable HLS slot for one currently authorized offer."""
        now = at or datetime.now(timezone.utc)
        if (
            len(session_id) != 32 or any(char not in "0123456789abcdef" for char in session_id)
            or not principal_scope.strip() or not offer_id.strip() or not grant_id.strip()
            or not package_root or not Path(package_root).is_absolute()
            or reserved_bytes <= 0 or reserved_bytes > 16 * 1024**3
            or not 1 <= maximum_scope_sessions <= 4
            or not maximum_scope_sessions <= maximum_global_sessions <= 16
            or now.tzinfo is None or now.utcoffset() is None
            or expires_at.tzinfo is None or expires_at.utcoffset() is None
            or not now < expires_at <= now + timedelta(hours=4)
        ):
            raise ValueError("HLS session reservation is invalid.")
        destination = Path(package_root)
        try:
            parent_info = destination.parent.lstat()
            if not stat.S_ISDIR(parent_info.st_mode) or parent_info.st_mode & 0o077:
                raise CatalogError("HLS session root must be a private real directory.")
            if destination.parent.resolve(strict=True) / destination.name != destination:
                raise CatalogError("HLS session package path must be canonical.")
        except CatalogError:
            raise
        except OSError as exc:
            raise CatalogError("HLS session root is unavailable.") from exc

        now_utc = now.astimezone(timezone.utc)
        expires_utc = expires_at.astimezone(timezone.utc)
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?",
                (principal_scope, offer_id),
            ).fetchone()
            grant_row = db.execute(
                "SELECT permissions,valid_from,valid_until,revoked_at FROM media_offer_grants "
                "WHERE principal_scope=? AND grant_id=? AND offer_id=?",
                (principal_scope, grant_id, offer_id),
            ).fetchone()
            if row is None or grant_row is None:
                raise CatalogError("HLS offer or playback grant is unavailable.")
            try:
                offer = DeliveryOffer.from_dict(json.loads(row[0]))
                grant = OfferGrant(
                    grant_id=grant_id, offer_id=offer_id, principal_scope=principal_scope,
                    permissions=frozenset(json.loads(grant_row[0])),
                    valid_from=datetime.fromisoformat(grant_row[1]) if grant_row[1] else None,
                    valid_until=datetime.fromisoformat(grant_row[2]) if grant_row[2] else None,
                    revoked_at=datetime.fromisoformat(grant_row[3]) if grant_row[3] else None,
                )
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("HLS offer or playback grant is malformed.") from exc
            evidence = offer.verified_readiness_evidence
            catalog_item = db.execute(
                "SELECT source_revision,freshness FROM provider_media_items "
                "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
                (offer.provider, principal_scope, offer.provider_item_id),
            ).fetchone()
            freshness_cutoff = now_utc - timedelta(minutes=5)
            if (
                offer.principal_scope != principal_scope
                or offer.readiness != OfferReadiness.ready or evidence is None
                or evidence.kind != OfferEvidenceKind.destination_readback
                or evidence.source_revision != offer.source_revision
                or evidence.provider_item_id != offer.provider_item_id
                or evidence.content_sha256 is None or evidence.destination_path_sha256 is None
                or (
                    offer.provider != "ozma-local"
                    and offer.observed_at.astimezone(timezone.utc) < freshness_cutoff
                )
                or (
                    offer.provider != "ozma-local"
                    and evidence.observed_at.astimezone(timezone.utc) < freshness_cutoff
                )
                or catalog_item is None or catalog_item[0] != offer.source_revision
                or catalog_item[1] != CatalogFreshness.fresh.value
                or not grant.allows_playback(offer, principal_scope, now_utc)
                or not self._placement_source_grant_is_active_in_db(
                    db, principal_scope, offer_id, at=now_utc,
                )
            ):
                raise CatalogError("HLS requires a fresh ready offer and active viewer grant.")
            if db.execute(
                "SELECT 1 FROM media_hls_sessions WHERE session_id=?", (session_id,),
            ).fetchone():
                raise CatalogError("HLS session ID already exists.")
            active_for_scope = db.execute(
                "SELECT COUNT(*) FROM media_hls_sessions "
                "WHERE principal_scope=? AND expires_at>?",
                (principal_scope, now_utc.isoformat()),
            ).fetchone()[0]
            active_global = db.execute(
                "SELECT COUNT(*) FROM media_hls_sessions WHERE expires_at>?",
                (now_utc.isoformat(),),
            ).fetchone()[0]
            if active_for_scope >= maximum_scope_sessions or active_global >= maximum_global_sessions:
                raise CatalogError("HLS session capacity is full.")
            db.execute("""
                INSERT INTO media_hls_sessions (
                    session_id,principal_scope,offer_id,grant_id,offer_payload,package_root,
                    source_sha256,source_revision,state,reserved_bytes,total_bytes,created_at,expires_at
                ) VALUES (?,?,?,?,?,?,?,?,'building',?,0,?,?)
            """, (
                session_id, principal_scope, offer_id, grant_id,
                json.dumps(offer.to_dict(), sort_keys=True, separators=(",", ":")),
                str(destination), evidence.content_sha256, offer.source_revision,
                reserved_bytes, now_utc.isoformat(), expires_utc.isoformat(),
            ))
            return HlsSessionRecord(
                session_id, principal_scope, offer_id, grant_id, offer, destination,
                evidence.content_sha256, offer.source_revision, 0, expires_utc,
            )

    def publish_hls_session(
        self, session_id: str, *, total_bytes: int,
        audio_stream_index: int | None = None, audio_language: str | None = None,
        subtitle_stream_index: int | None = None, subtitle_language: str | None = None,
        subtitle_kind: str | None = None,
    ) -> HlsSessionRecord:
        if total_bytes <= 0:
            raise ValueError("Published HLS session must contain media bytes.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT principal_scope,offer_id,grant_id,offer_payload,package_root,source_sha256,"
                "source_revision,reserved_bytes,expires_at FROM media_hls_sessions "
                "WHERE session_id=? AND state='building'", (session_id,),
            ).fetchone()
            if row is None:
                raise CatalogError("HLS build reservation is unavailable.")
            if total_bytes > row[7]:
                raise CatalogError("HLS package exceeds its durable output reservation.")
            package_root = Path(row[4])
            try:
                info = package_root.lstat()
                master = package_root / "master.m3u8"
                master_info = master.lstat()
                if (
                    not stat.S_ISDIR(info.st_mode) or info.st_mode & 0o077
                    or not stat.S_ISREG(master_info.st_mode) or master_info.st_mode & 0o077
                ):
                    raise CatalogError("HLS package is not private and complete.")
                offer = DeliveryOffer.from_dict(json.loads(row[3]))
            except CatalogError:
                raise
            except (OSError, TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("HLS package or session metadata is unavailable.") from exc
            if audio_stream_index is not None and audio_stream_index < 0:
                raise ValueError("HLS audio stream index cannot be negative.")
            if subtitle_stream_index is not None and subtitle_stream_index < 0:
                raise ValueError("HLS subtitle stream index cannot be negative.")
            if subtitle_kind not in {None, "text", "image"}:
                raise ValueError("HLS subtitle kind is invalid.")
            changed = db.execute(
                "UPDATE media_hls_sessions SET state='ready',total_bytes=?,audio_stream_index=?,audio_language=?,"
                "subtitle_stream_index=?,subtitle_language=?,subtitle_kind=? "
                "WHERE session_id=? AND state='building' AND reserved_bytes>=?",
                (total_bytes, audio_stream_index, audio_language, subtitle_stream_index,
                 subtitle_language, subtitle_kind, session_id, total_bytes),
            ).rowcount
            if changed != 1:
                raise CatalogError("HLS session could not be published.")
            return HlsSessionRecord(
                session_id, row[0], row[1], row[2], offer, package_root,
                row[5], row[6], total_bytes, datetime.fromisoformat(row[8]),
                audio_stream_index, audio_language,
                subtitle_stream_index, subtitle_language, subtitle_kind,
            )

    def get_hls_session(
        self, session_id: str, principal_scope: str, *, at: datetime | None = None,
    ) -> HlsSessionRecord | None:
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("HLS session lookup time must include a timezone.")
        with closing(self._connect()) as db:
            row = db.execute("""
                SELECT principal_scope,offer_id,grant_id,offer_payload,package_root,
                       source_sha256,source_revision,total_bytes,expires_at,audio_stream_index,audio_language,
                       subtitle_stream_index,subtitle_language,subtitle_kind
                FROM media_hls_sessions
                WHERE session_id=? AND principal_scope=? AND state='ready' AND expires_at>?
            """, (session_id, principal_scope, now.astimezone(timezone.utc).isoformat())).fetchone()
        if row is None:
            return None
        try:
            return HlsSessionRecord(
                session_id, row[0], row[1], row[2], DeliveryOffer.from_dict(json.loads(row[3])),
                Path(row[4]), row[5], row[6], row[7], datetime.fromisoformat(row[8]), row[9], row[10],
                row[11], row[12], row[13],
            )
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored HLS session metadata is malformed.") from exc

    def find_reusable_hls_session(
        self, principal_scope: str, offer_id: str, grant_id: str,
        audio_stream_index: int | None, subtitle_stream_index: int | None,
        *, at: datetime | None = None,
    ) -> HlsSessionRecord | None:
        """Find a live package for the exact viewer, offer, grant and tracks."""
        now = at or datetime.now(timezone.utc)
        if (
            not principal_scope.strip() or not offer_id.strip() or not grant_id.strip()
            or now.tzinfo is None or now.utcoffset() is None
        ):
            raise ValueError("HLS reuse lookup requires scoped identity and timezone-aware time.")
        with closing(self._connect()) as db:
            row = db.execute("""
                SELECT session_id FROM media_hls_sessions
                WHERE principal_scope=? AND offer_id=? AND grant_id=? AND state='ready'
                  AND audio_stream_index IS ? AND subtitle_stream_index IS ? AND expires_at>?
                ORDER BY created_at DESC, session_id DESC LIMIT 1
            """, (
                principal_scope, offer_id, grant_id, audio_stream_index,
                subtitle_stream_index, now.astimezone(timezone.utc).isoformat(),
            )).fetchone()
        if row is None:
            return None
        return self.get_hls_session(row[0], principal_scope, at=now)

    def save_playback_progress(
        self, principal_scope: str, work_id: str, edition_id: str,
        position_ms: int, duration_ms: int, *, at: datetime | None = None,
    ) -> dict[str, Any]:
        """Persist resume state under the viewer and exact media edition."""
        now = at or datetime.now(timezone.utc)
        if (
            not principal_scope.strip() or not work_id.strip() or not edition_id.strip()
            or len(work_id) > 256 or len(edition_id) > 256
            or isinstance(position_ms, bool) or not isinstance(position_ms, int) or position_ms < 0
            or isinstance(duration_ms, bool) or not isinstance(duration_ms, int)
            or not 1_000 <= duration_ms <= 24 * 60 * 60 * 1000
            or position_ms > duration_ms
            or now.tzinfo is None or now.utcoffset() is None
        ):
            raise ValueError("Playback progress is invalid.")
        watched = position_ms >= duration_ms * 0.9
        stored_position = duration_ms if watched else position_ms
        updated_at = now.astimezone(timezone.utc).isoformat()
        with closing(self._connect()) as db, db:
            db.execute("""
                INSERT INTO media_playback_progress (
                    principal_scope,work_id,edition_id,position_ms,duration_ms,watched,updated_at
                ) VALUES (?,?,?,?,?,?,?)
                ON CONFLICT(principal_scope,work_id,edition_id) DO UPDATE SET
                    position_ms=excluded.position_ms,duration_ms=excluded.duration_ms,
                    watched=excluded.watched,updated_at=excluded.updated_at
            """, (
                principal_scope, work_id, edition_id, stored_position,
                duration_ms, int(watched), updated_at,
            ))
        return {
            "principal_scope": principal_scope, "work_id": work_id, "edition_id": edition_id,
            "position_ms": stored_position, "duration_ms": duration_ms,
            "watched": watched, "updated_at": updated_at,
        }

    def get_playback_progress(
        self, principal_scope: str, work_id: str, edition_id: str,
    ) -> dict[str, Any] | None:
        if not principal_scope.strip() or not work_id.strip() or not edition_id.strip():
            raise ValueError("Playback progress identity is invalid.")
        with closing(self._connect()) as db:
            row = db.execute("""
                SELECT position_ms,duration_ms,watched,updated_at
                FROM media_playback_progress
                WHERE principal_scope=? AND work_id=? AND edition_id=?
            """, (principal_scope, work_id, edition_id)).fetchone()
        if row is None:
            return None
        return {
            "principal_scope": principal_scope, "work_id": work_id, "edition_id": edition_id,
            "position_ms": row[0], "duration_ms": row[1], "watched": bool(row[2]),
            "updated_at": row[3],
        }

    def list_migration_progress_for_export(self) -> tuple[dict[str, Any], ...]:
        """Export native progress with explicit Jellyfin account and item matches."""
        with closing(self._connect()) as db:
            mappings = db.execute(
                "SELECT provider_user_id,ozma_user_id,principal_scope FROM media_migration_viewer_mappings "
                "WHERE provider='jellyfin' AND state='current' ORDER BY principal_scope",
            ).fetchall()
            output: list[dict[str, Any]] = []
            for provider_user_id, ozma_user_id, scope in mappings:
                catalog_rows = db.execute(
                    "SELECT provider_item_id,title,media_type,provider_ids FROM provider_media_items "
                    "WHERE provider='jellyfin' AND principal_scope=? AND freshness='fresh'",
                    (scope,),
                ).fetchall()
                item_by_identity: dict[tuple[str, str], list[tuple[str, str]]] = {}
                for provider_item_id, title, media_type, provider_ids_json in catalog_rows:
                    identity = project_media_identity(
                        "jellyfin", provider_item_id, media_type, json.loads(provider_ids_json),
                    )
                    if identity is not None:
                        item_by_identity.setdefault(
                            (identity["work_id"], identity["edition_id"]), [],
                        ).append((provider_item_id, title))
                progress_rows = db.execute(
                    "SELECT work_id,edition_id,position_ms,duration_ms,watched,updated_at "
                    "FROM media_playback_progress WHERE principal_scope=? ORDER BY work_id,edition_id",
                    (scope,),
                ).fetchall()
                for work_id, edition_id, position_ms, duration_ms, watched, updated_at in progress_rows:
                    matches = sorted(item_by_identity.get((work_id, edition_id), []))
                    output.append({
                        "provider": "jellyfin", "provider_user_id": provider_user_id,
                        "ozma_user_id": ozma_user_id, "principal_scope": scope,
                        "work_id": work_id, "edition_id": edition_id,
                        "provider_items": [
                            {"provider_item_id": item_id, "title": title}
                            for item_id, title in matches
                        ],
                        "provider_match_state": "matched" if matches else "unmatched",
                        "position_ms": position_ms, "duration_ms": duration_ms,
                        "playback_position_ticks": position_ms * 10_000,
                        "runtime_ticks": duration_ms * 10_000,
                        "watched": bool(watched), "played": bool(watched),
                        "updated_at": updated_at,
                    })
        return tuple(output)

    def get_provider_playback_progress(
        self, principal_scope: str, work_id: str, provider_item_id: str,
    ) -> dict[str, Any] | None:
        """Project fresh Jellyfin UserData without mixing it into native progress."""
        if not principal_scope.strip() or not work_id.strip() or not provider_item_id.strip():
            raise ValueError("Provider progress identity is invalid.")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT provider_item_id,media_type,provider_ids,raw_reference,source_revision,observed_at "
                "FROM provider_media_items WHERE provider='jellyfin' AND principal_scope=? "
                "AND provider_item_id=? AND freshness='fresh'",
                (principal_scope, provider_item_id),
            ).fetchall()
        for provider_item_id, media_type, ids_json, raw_json, revision, observed_at in rows:
            try:
                provider_ids = json.loads(ids_json)
                raw = json.loads(raw_json)
                if not isinstance(provider_ids, dict) or not isinstance(raw, dict):
                    raise ValueError("Stored provider fields are not objects.")
                identity = project_media_identity(
                    "jellyfin", provider_item_id, media_type, provider_ids,
                )
            except (TypeError, ValueError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored provider progress source is malformed.") from exc
            if identity is None or identity["work_id"] != work_id:
                continue
            user_data = raw.get("UserData")
            if not isinstance(user_data, dict):
                return None
            played = user_data.get("Played")
            ticks = user_data.get("PlaybackPositionTicks")
            runtime_ticks = raw.get("RunTimeTicks")
            if not isinstance(played, bool):
                return None
            if isinstance(ticks, bool) or not isinstance(ticks, int) or ticks < 0:
                ticks = None
            if isinstance(runtime_ticks, bool) or not isinstance(runtime_ticks, int) or runtime_ticks <= 0:
                runtime_ticks = None
            position_ms = ticks // 10_000 if ticks is not None else None
            duration_ms = runtime_ticks // 10_000 if runtime_ticks is not None else None
            if position_ms is not None and duration_ms is not None:
                position_ms = min(position_ms, duration_ms)
            if played:
                if duration_ms is not None:
                    position_ms = duration_ms
                elif position_ms is None:
                    position_ms = 0
            elif position_ms is None or position_ms <= 0:
                return None
            return {
                "source": "jellyfin", "principal_scope": principal_scope,
                "work_id": work_id, "edition_id": identity["edition_id"],
                "position_ms": position_ms, "duration_ms": duration_ms,
                "watched": played, "source_revision": revision,
                "observed_at": observed_at,
            }
        return None

    def list_continue_watching(
        self, principal_scope: str, *, limit: int = 20,
    ) -> list[dict[str, Any]]:
        """List bounded unwatched editions for one viewer with fresh identity and a grant."""
        if not isinstance(principal_scope, str) or not principal_scope.strip():
            return []
        if isinstance(limit, bool) or not isinstance(limit, int) or not 1 <= limit <= 100:
            raise ValueError("Continue-watching result limit must be between 1 and 100.")
        now = datetime.now(timezone.utc)
        with closing(self._connect()) as db:
            progress_cursor = db.cursor()
            progress_cursor.execute("""
                SELECT work_id,edition_id,position_ms,duration_ms,updated_at
                FROM media_playback_progress
                WHERE principal_scope=? AND watched=0 AND position_ms>0 AND position_ms<duration_ms
                ORDER BY updated_at DESC,work_id,edition_id
            """, (principal_scope,))
            entries: list[dict[str, Any]] = []
            try:
                for work_id, edition_id, position_ms, duration_ms, updated_at in progress_cursor:
                    offer_cursor = db.cursor()
                    offer_cursor.execute("""
                        SELECT o.payload,g.grant_id,g.permissions,g.valid_from,g.valid_until,g.revoked_at
                        FROM media_delivery_offers o
                        JOIN media_offer_grants g
                          ON g.principal_scope=o.principal_scope AND g.offer_id=o.offer_id
                        WHERE o.principal_scope=? AND o.work_id=?
                        ORDER BY o.observed_at DESC,o.offer_id,g.grant_id
                    """, (principal_scope, work_id))
                    matched_item: dict[str, Any] | None = None
                    try:
                        for (
                            payload, grant_id, permissions_json, valid_from,
                            valid_until, revoked_at,
                        ) in offer_cursor:
                            offer = DeliveryOffer.from_dict(json.loads(payload))
                            if (
                                offer.work_id != work_id
                                or offer.edition_id != edition_id
                                or offer.principal_scope != principal_scope
                            ):
                                continue
                            grant = OfferGrant(
                                grant_id=grant_id, offer_id=offer.offer_id,
                                principal_scope=principal_scope,
                                permissions=frozenset(json.loads(permissions_json)),
                                valid_from=datetime.fromisoformat(valid_from) if valid_from else None,
                                valid_until=datetime.fromisoformat(valid_until) if valid_until else None,
                                revoked_at=datetime.fromisoformat(revoked_at) if revoked_at else None,
                            )
                            if not grant.allows_playback(offer, principal_scope, now):
                                continue
                            if not self._placement_source_grant_is_active_in_db(
                                db, principal_scope, offer.offer_id, at=now,
                            ):
                                continue
                            catalog_row = db.execute(
                                "SELECT provider,provider_item_id,principal_scope,title,title_key,"
                                "media_type,release_year,provider_ids,raw_reference,source_revision,"
                                "observed_at,freshness,metadata_overrides,identity_review_namespace,"
                                "identity_review_value,identity_review_source_revision,"
                                "identity_reviewed_by,identity_reviewed_at "
                                "FROM provider_media_items "
                                "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
                                (offer.provider, principal_scope, offer.provider_item_id),
                            ).fetchone()
                            if (
                                catalog_row is None
                                or catalog_row[9] != offer.source_revision
                                or catalog_row[11] != CatalogFreshness.fresh.value
                            ):
                                continue
                            item = self._row_to_item(catalog_row)
                            identity = item.get("media_identity")
                            if (
                                not isinstance(identity, dict)
                                or identity.get("work_id") != work_id
                                or identity.get("edition_id") != edition_id
                                or item["provider"] != offer.provider
                                or item["provider_item_id"] != offer.provider_item_id
                            ):
                                continue
                            matched_item = item
                            break
                    except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                        raise CatalogError("Stored delivery offer or grant is malformed.") from exc
                    finally:
                        offer_cursor.close()
                    if matched_item is None:
                        continue
                    entries.append({
                        "work_id": work_id,
                        "edition_id": edition_id,
                        "position_ms": int(position_ms),
                        "duration_ms": int(duration_ms),
                        "updated_at": updated_at,
                        "title": matched_item["title"],
                        "provider": matched_item["provider"],
                        "provider_item_id": matched_item["provider_item_id"],
                        "media_type": matched_item["media_type"],
                    })
                    if len(entries) >= limit:
                        break
            finally:
                progress_cursor.close()
            return entries

    def discard_hls_session(
        self, session_id: str, *, principal_scope: str | None = None,
    ) -> Path | None:
        with closing(self._connect()) as db, db:
            if principal_scope is None:
                row = db.execute(
                    "SELECT package_root FROM media_hls_sessions WHERE session_id=?",
                    (session_id,),
                ).fetchone()
            else:
                row = db.execute(
                    "SELECT package_root FROM media_hls_sessions "
                    "WHERE session_id=? AND principal_scope=?",
                    (session_id, principal_scope),
                ).fetchone()
            if row is None:
                return None
            if principal_scope is None:
                db.execute("DELETE FROM media_hls_sessions WHERE session_id=?", (session_id,))
            else:
                db.execute(
                    "DELETE FROM media_hls_sessions WHERE session_id=? AND principal_scope=?",
                    (session_id, principal_scope),
                )
            return Path(row[0])

    def cleanup_hls_sessions(
        self, *, at: datetime | None = None, abandoned_after: timedelta = timedelta(minutes=30),
    ) -> tuple[Path, ...]:
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None or abandoned_after <= timedelta(0):
            raise ValueError("HLS cleanup requires a timezone-aware time and positive cutoff.")
        cutoff = (now.astimezone(timezone.utc) - abandoned_after).isoformat()
        when = now.astimezone(timezone.utc).isoformat()
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            rows = db.execute("""
                SELECT package_root FROM media_hls_sessions
                WHERE expires_at<=? OR (state='building' AND created_at<=?)
            """, (when, cutoff)).fetchall()
            db.execute("""
                DELETE FROM media_hls_sessions
                WHERE expires_at<=? OR (state='building' AND created_at<=?)
            """, (when, cutoff))
            return tuple(Path(row[0]) for row in rows)

    def get_offer_grant(
        self, principal_scope: str, grant_id: str, offer_id: str,
    ) -> OfferGrant | None:
        """Read a persisted grant bound to the exact viewer and offer."""
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT permissions,valid_from,valid_until,revoked_at FROM media_offer_grants "
                "WHERE principal_scope=? AND grant_id=? AND offer_id=?",
                (principal_scope, grant_id, offer_id),
            ).fetchone()
        if row is None:
            return None
        try:
            return OfferGrant(
                grant_id=grant_id, offer_id=offer_id, principal_scope=principal_scope,
                permissions=frozenset(json.loads(row[0])),
                valid_from=datetime.fromisoformat(row[1]) if row[1] else None,
                valid_until=datetime.fromisoformat(row[2]) if row[2] else None,
                revoked_at=datetime.fromisoformat(row[3]) if row[3] else None,
            )
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored offer grant is malformed.") from exc

    def _publish_verified_offer_in_transaction(
        self,
        db: sqlite3.Connection,
        offer: DeliveryOffer,
        evidence: OfferEvidence,
        grant: OfferGrant,
        now: datetime,
    ) -> bool:
        """Validate and write one offer using the caller's open transaction."""
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Verified offer publication time must include a timezone.")
        if (
            offer.readiness != OfferReadiness.ready
            or offer.verified_readiness_evidence != evidence
            or offer.observed_at != evidence.observed_at
            or evidence.kind != OfferEvidenceKind.destination_readback
            or evidence.source_revision != offer.source_revision
            or evidence.provider_item_id != offer.provider_item_id
            or evidence.content_sha256 is None
            or evidence.destination_path_sha256 is None
            or evidence.video_codec != offer.video_codec.casefold()
            or evidence.width != offer.width or evidence.height != offer.height
            or grant.offer_id != offer.offer_id
            or grant.principal_scope != offer.principal_scope
            or "playback.read" not in grant.permissions
            or not grant.allows_playback(offer, offer.principal_scope, now)
        ):
            raise CatalogError("Verified offer, readback, and viewer grant do not agree.")
        payload = json.dumps(offer.to_dict(), sort_keys=True, separators=(",", ":"))
        grant_payload = (
            json.dumps(sorted(grant.permissions)),
            grant.valid_from.astimezone(timezone.utc).isoformat() if grant.valid_from else None,
            grant.valid_until.astimezone(timezone.utc).isoformat() if grant.valid_until else None,
            grant.revoked_at.astimezone(timezone.utc).isoformat() if grant.revoked_at else None,
        )
        catalog_item = db.execute(
            "SELECT source_revision,freshness FROM provider_media_items "
            "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
            (offer.provider, offer.principal_scope, offer.provider_item_id),
        ).fetchone()
        if (
            catalog_item is None
            or catalog_item[1] != CatalogFreshness.fresh.value
            or catalog_item[0] != offer.source_revision
        ):
            raise CatalogError("Verified offer does not match a fresh catalog item revision.")
        stored = db.execute(
            "SELECT observed_at,payload FROM media_delivery_offers "
            "WHERE principal_scope=? AND offer_id=?",
            (offer.principal_scope, offer.offer_id),
        ).fetchone()
        if stored is not None and stored[0] > offer.observed_at.astimezone(timezone.utc).isoformat():
            raise CatalogError("Verified offer readback is older than the stored offer.")
        existing_grant = db.execute(
            "SELECT permissions,valid_from,valid_until,revoked_at FROM media_offer_grants "
            "WHERE principal_scope=? AND grant_id=? AND offer_id=?",
            (grant.principal_scope, grant.grant_id, grant.offer_id),
        ).fetchone()
        if stored is not None and stored[1] == payload:
            if existing_grant is not None and tuple(existing_grant) == grant_payload:
                return False
            raise CatalogError("Verified offer conflicts with a different grant using the same identity.")
        if existing_grant is not None:
            raise CatalogError("Verified offer grant identity is already in use.")
        if stored is not None:
            db.execute(
                "UPDATE media_offer_grants SET revoked_at=? "
                "WHERE principal_scope=? AND offer_id=? AND grant_id!=? AND revoked_at IS NULL",
                (
                    now.astimezone(timezone.utc).isoformat(), grant.principal_scope,
                    grant.offer_id, grant.grant_id,
                ),
            )
        db.execute(
            "INSERT INTO media_delivery_offers "
            "(principal_scope,offer_id,work_id,observed_at,payload) VALUES (?,?,?,?,?) "
            "ON CONFLICT(principal_scope,offer_id) DO UPDATE SET "
            "work_id=excluded.work_id,observed_at=excluded.observed_at,payload=excluded.payload",
            (
                offer.principal_scope, offer.offer_id, offer.work_id,
                offer.observed_at.astimezone(timezone.utc).isoformat(), payload,
            ),
        )
        try:
            db.execute(
                "INSERT INTO media_offer_grants "
                "(principal_scope,grant_id,offer_id,permissions,valid_from,valid_until,revoked_at) "
                "VALUES (?,?,?,?,?,?,?)",
                (grant.principal_scope, grant.grant_id, grant.offer_id, *grant_payload),
            )
        except sqlite3.IntegrityError as exc:
            raise CatalogError("Verified offer grant identity is already in use.") from exc
        return True

    def publish_verified_offer(
        self,
        offer: DeliveryOffer,
        evidence: OfferEvidence,
        grant: OfferGrant,
        *,
        at: datetime | None = None,
    ) -> bool:
        """Atomically publish a fresh catalog readback offer and its grant."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Verified offer publication time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            return self._publish_verified_offer_in_transaction(db, offer, evidence, grant, now)

    def put_offer_grant(self, grant: OfferGrant) -> None:
        """Record an externally authorized offer grant; callers enforce authority.

        Grant identities are immutable. Renewed authority must use a new grant
        ID, and revocation is terminal for the recorded grant.
        """
        try:
            with closing(self._connect()) as db, db:
                db.execute("""
                    INSERT INTO media_offer_grants
                        (principal_scope,grant_id,offer_id,permissions,valid_from,valid_until,revoked_at)
                    VALUES (?,?,?,?,?,?,?)
                """, (
                    grant.principal_scope, grant.grant_id, grant.offer_id,
                    json.dumps(sorted(grant.permissions)),
                    grant.valid_from.astimezone(timezone.utc).isoformat() if grant.valid_from else None,
                    grant.valid_until.astimezone(timezone.utc).isoformat() if grant.valid_until else None,
                    grant.revoked_at.astimezone(timezone.utc).isoformat() if grant.revoked_at else None,
                ))
        except sqlite3.IntegrityError as exc:
            raise CatalogError("Offer grant identity is duplicated or its scoped offer is unavailable.") from exc

    def revoke_offer_grant(
        self, principal_scope: str, grant_id: str, *, at: datetime | None = None,
    ) -> bool:
        """Withdraw a stored grant once; later retries cannot reactivate it."""
        when = at or datetime.now(timezone.utc)
        if when.tzinfo is None or when.utcoffset() is None:
            raise ValueError("Grant revocation time must include a timezone.")
        with closing(self._connect()) as db, db:
            cursor = db.execute("""
                UPDATE media_offer_grants SET revoked_at=?
                WHERE principal_scope=? AND grant_id=? AND revoked_at IS NULL
            """, (when.astimezone(timezone.utc).isoformat(), principal_scope, grant_id))
            return cursor.rowcount == 1

    def revoke_delivery_offer_grants_for_item(
        self, principal_scope: str, provider_item_id: str, *, at: datetime | None = None,
    ) -> int:
        """Withdraw every cached rendition grant after source authorization fails."""
        when = at or datetime.now(timezone.utc)
        if (
            not principal_scope.strip() or not provider_item_id.strip()
            or when.tzinfo is None or when.utcoffset() is None
        ):
            raise ValueError("Offer grant withdrawal requires a scoped item and timezone-aware time.")
        with closing(self._connect()) as db, db:
            cursor = db.execute("""
                UPDATE media_offer_grants SET revoked_at=?
                WHERE principal_scope=? AND revoked_at IS NULL AND offer_id IN (
                    SELECT offer_id FROM media_delivery_offers
                    WHERE principal_scope=? AND json_valid(payload)
                      AND json_extract(payload,'$.provider_item_id')=?
                )
            """, (
                when.astimezone(timezone.utc).isoformat(), principal_scope,
                principal_scope, provider_item_id,
            ))
            return cursor.rowcount

    def select_delivery_offer(
        self, request: OfferRequest, *, at: datetime | None = None,
        representation: tuple[str, str, str] | None = None,
        rendition_id: str | None = None,
    ) -> OfferSelection | None:
        """Select only offers and grants in the request's exact principal scope.

        The caller must authorize access to this principal scope before using
        the catalog. This method does not grant access based on possession of
        the database connection. An optional (provider, provider item ID,
        source revision) restricts candidates before ranking. This prevents a
        sibling representation from replacing an explicit viewer choice.
        """
        with closing(self._connect()) as db:
            rows = db.execute("""
                SELECT o.payload,g.grant_id,g.offer_id,g.principal_scope,g.permissions,
                       g.valid_from,g.valid_until,g.revoked_at
                FROM media_delivery_offers o
                JOIN media_offer_grants g
                  ON g.principal_scope=o.principal_scope AND g.offer_id=o.offer_id
                WHERE o.principal_scope=? AND o.work_id=?
                ORDER BY o.offer_id,g.grant_id
            """, (request.principal_scope, request.work_id)).fetchall()
        offers_by_id: dict[str, DeliveryOffer] = {}
        grants: list[OfferGrant] = []
        checked_at = at or datetime.now(timezone.utc)
        if checked_at.tzinfo is None or checked_at.utcoffset() is None:
            raise ValueError("Offer selection time must include a timezone.")
        try:
            for row in rows:
                offer = DeliveryOffer.from_dict(json.loads(row[0]))
                if representation is not None and representation != (
                    offer.provider, offer.provider_item_id, offer.source_revision,
                ):
                    continue
                if rendition_id is not None and offer.rendition_id != rendition_id:
                    continue
                grant = OfferGrant(
                    grant_id=row[1], offer_id=row[2], principal_scope=row[3],
                    permissions=frozenset(json.loads(row[4])),
                    valid_from=datetime.fromisoformat(row[5]) if row[5] else None,
                    valid_until=datetime.fromisoformat(row[6]) if row[6] else None,
                    revoked_at=datetime.fromisoformat(row[7]) if row[7] else None,
                )
                if (
                    grant.allows_playback(offer, request.principal_scope, checked_at)
                    and self._placement_source_grant_is_active(
                        request.principal_scope, offer.offer_id, at=checked_at,
                    )
                ):
                    offers_by_id[offer.offer_id] = offer
                    grants.append(grant)
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored delivery offer or grant is malformed.") from exc
        return select_delivery_offer(offers_by_id.values(), grants, request, at=at)

    def reserve_tuner_for_workflow_job(
        self, job_id: str, *, principal_scope: str, at: datetime | None = None,
    ) -> TunerRecordingReservation:
        """Atomically reserve a single tuner for a validated one-off job.

        An overlapping request is persisted with ``state='conflict'`` and a
        conflict count. It never replaces or preempts an accepted recording.
        """
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Tuner reservation time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_tuner_reservations WHERE workflow_job_id=?",
                (job_id,),
            ).fetchone()
            if row is not None:
                existing = self._decode_tuner_reservation(row[0])
                if existing.principal_scope != principal_scope:
                    raise CatalogError("Tuner reservation is unavailable in this principal scope.")
                return existing

            job_row = db.execute(
                "SELECT payload,state FROM media_workflow_jobs WHERE job_id=? AND principal_scope=?",
                (job_id, principal_scope),
            ).fetchone()
            if job_row is None:
                raise CatalogError("Tuner workflow job is unavailable in this principal scope.")
            job = self._decode_media_workflow_job(job_row[0])
            if job.state != MediaWorkflowJobState.planned:
                raise CatalogError("Only a planned workflow can reserve a tuner recording.")
            definition = MediaWorkflowDefinition.from_dict(job.workflow)
            if definition.capture_kind != MediaCaptureKind.tuner_record:
                raise CatalogError("Workflow does not define a tuner recording.")
            capture = next(
                step for step in definition.steps if step.kind == MediaWorkflowStepKind.capture
            )
            binding = next(item for item in definition.bindings if item.binding_id == capture.binding_id)
            config = capture.config
            start = datetime.fromisoformat(str(config["start_utc"]).replace("Z", "+00:00"))
            start = start.astimezone(timezone.utc)
            end = start + timedelta(seconds=int(config["duration_seconds"]))
            start_text, end_text = start.isoformat(), end.isoformat()
            overlapping = db.execute("""
                SELECT COUNT(*) FROM media_tuner_reservations
                WHERE tuner_id=? AND state IN ('scheduled','recording')
                  AND start_utc < ? AND end_utc > ?
            """, (binding.resource_id, end_text, start_text)).fetchone()[0]
            state = TunerReservationState.conflict if overlapping else TunerReservationState.scheduled
            key = hashlib.sha256(f"{binding.resource_id}\0{job_id}".encode()).hexdigest()
            retention = config.get("retention_until_utc")
            reservation = TunerRecordingReservation(
                reservation_id=key[:32], principal_scope=principal_scope,
                workflow_job_id=job_id, tuner_id=binding.resource_id,
                channel_id=str(config["channel_id"]), start_utc=start, end_utc=end,
                state=state, conflict_count=int(overlapping), revision=0,
                guide_revision=config.get("guide_revision"),
                retention_until=(
                    datetime.fromisoformat(str(retention).replace("Z", "+00:00")).astimezone(timezone.utc)
                    if retention is not None else None
                ),
                created_at=now.astimezone(timezone.utc), updated_at=now.astimezone(timezone.utc),
            )
            db.execute(
                "INSERT INTO media_tuner_reservations"
                "(reservation_id,workflow_job_id,tuner_id,principal_scope,start_utc,end_utc,retention_until,state,revision,payload) "
                "VALUES (?,?,?,?,?,?,?,?,?,?)",
                (reservation.reservation_id, reservation.workflow_job_id, reservation.tuner_id,
                 reservation.principal_scope, start_text, end_text,
                 reservation.retention_until.isoformat() if reservation.retention_until else None,
                 reservation.state.value,
                 reservation.revision,
                 json.dumps(reservation.to_dict(), sort_keys=True, separators=(",", ":"))),
            )
            return reservation

    def get_tuner_reservation(
        self, job_id: str, *, principal_scope: str,
    ) -> TunerRecordingReservation | None:
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT payload FROM media_tuner_reservations "
                "WHERE workflow_job_id=? AND principal_scope=?",
                (job_id, principal_scope),
            ).fetchone()
        return None if row is None else self._decode_tuner_reservation(row[0])

    def update_tuner_reservation_guide(
        self, job_id: str, *, principal_scope: str, channel_id: str,
        guide_revision: str, expected_revision: int, at: datetime | None = None,
    ) -> TunerRecordingReservation:
        """Apply an explicit EPG remap to a not-yet-started recording."""
        if not channel_id.strip() or len(channel_id) > 128 or not guide_revision.strip() or len(guide_revision) > 128:
            raise ValueError("Updated guide channel and revision are required and bounded.")
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("EPG update time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_tuner_reservations "
                "WHERE workflow_job_id=? AND principal_scope=?",
                (job_id, principal_scope),
            ).fetchone()
            if row is None:
                raise CatalogError("Tuner reservation is unavailable in this principal scope.")
            current = self._decode_tuner_reservation(row[0])
            if (
                current.revision != expected_revision
                or current.state not in {TunerReservationState.scheduled, TunerReservationState.conflict}
                or current.start_utc <= now.astimezone(timezone.utc)
            ):
                raise CatalogError("EPG mapping can change only before a scheduled recording starts.")
            updated = replace(
                current, channel_id=channel_id, guide_revision=guide_revision,
                revision=current.revision + 1, updated_at=now.astimezone(timezone.utc),
            )
            self._save_tuner_reservation(db, updated, expected_revision=current.revision)
            return updated

    def list_tuner_retention_due(
        self, *, at: datetime, principal_scope: str | None = None, limit: int = 100,
    ) -> list[TunerRecordingReservation]:
        """List completed recordings whose declared retention deadline elapsed."""
        if at.tzinfo is None or at.utcoffset() is None:
            raise ValueError("Retention query time must include a timezone.")
        if not 1 <= limit <= 1000:
            raise ValueError("Retention query limit must be from 1 to 1000.")
        query = (
            "SELECT payload FROM media_tuner_reservations WHERE state='completed' "
            "AND retention_until IS NOT NULL"
        )
        params: list[object] = []
        if principal_scope is not None:
            query += " AND principal_scope=?"
            params.append(principal_scope)
        query += " ORDER BY end_utc,workflow_job_id LIMIT ?"
        params.append(limit)
        with closing(self._connect()) as db:
            rows = db.execute(query, params).fetchall()
        due_at = at.astimezone(timezone.utc)
        return [
            reservation for row in rows
            if (reservation := self._decode_tuner_reservation(row[0])).retention_is_due(at=due_at)
        ]

    def list_tuner_reservations(
        self, tuner_id: str, *, start: datetime, end: datetime,
        principal_scope: str | None = None,
    ) -> list[TunerRecordingReservation]:
        if start.tzinfo is None or start.utcoffset() is None or end.tzinfo is None or end.utcoffset() is None:
            raise ValueError("Tuner reservation query times must include timezones.")
        if start >= end:
            raise ValueError("Tuner reservation query range is invalid.")
        query = (
            "SELECT payload FROM media_tuner_reservations WHERE tuner_id=? "
            "AND start_utc<? AND end_utc>?"
        )
        params: list[object] = [
            tuner_id, end.astimezone(timezone.utc).isoformat(),
            start.astimezone(timezone.utc).isoformat(),
        ]
        if principal_scope is not None:
            query += " AND principal_scope=?"
            params.append(principal_scope)
        query += " ORDER BY start_utc,workflow_job_id"
        with closing(self._connect()) as db:
            rows = db.execute(query, params).fetchall()
        return [self._decode_tuner_reservation(row[0]) for row in rows]

    def reconsider_tuner_conflict(
        self, job_id: str, *, principal_scope: str, expected_revision: int,
        at: datetime | None = None,
    ) -> TunerRecordingReservation:
        """Recheck a previously conflicted request after schedule changes."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Tuner reconsideration time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_tuner_reservations "
                "WHERE workflow_job_id=? AND principal_scope=?",
                (job_id, principal_scope),
            ).fetchone()
            if row is None:
                raise CatalogError("Tuner reservation is unavailable in this principal scope.")
            current = self._decode_tuner_reservation(row[0])
            if current.state != TunerReservationState.conflict or current.revision != expected_revision:
                raise CatalogError("Tuner conflict changed before it could be reconsidered.")
            count = db.execute("""
                SELECT COUNT(*) FROM media_tuner_reservations
                WHERE tuner_id=? AND workflow_job_id!=? AND state IN ('scheduled','recording')
                  AND start_utc < ? AND end_utc > ?
            """, (current.tuner_id, job_id, current.end_utc.astimezone(timezone.utc).isoformat(),
                  current.start_utc.astimezone(timezone.utc).isoformat())).fetchone()[0]
            updated = replace(
                current,
                state=TunerReservationState.conflict if count else TunerReservationState.scheduled,
                conflict_count=int(count), revision=current.revision + 1,
                updated_at=now.astimezone(timezone.utc),
            )
            self._save_tuner_reservation(db, updated, expected_revision=current.revision)
            return updated

    def transition_tuner_reservation(
        self, job_id: str, *, principal_scope: str, state: TunerReservationState,
        expected_revision: int, at: datetime | None = None,
    ) -> TunerRecordingReservation:
        """Record observed recording start, completion, miss, or cancellation."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Tuner reservation transition time must include a timezone.")
        allowed = {
            TunerReservationState.scheduled: {
                TunerReservationState.recording, TunerReservationState.missed,
                TunerReservationState.cancelled,
            },
            TunerReservationState.recording: {
                TunerReservationState.completed, TunerReservationState.missed,
                TunerReservationState.cancelled,
            },
            TunerReservationState.conflict: {TunerReservationState.cancelled},
            TunerReservationState.completed: set(),
            TunerReservationState.missed: set(),
            TunerReservationState.cancelled: set(),
        }
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_tuner_reservations "
                "WHERE workflow_job_id=? AND principal_scope=?",
                (job_id, principal_scope),
            ).fetchone()
            if row is None:
                raise CatalogError("Tuner reservation is unavailable in this principal scope.")
            current = self._decode_tuner_reservation(row[0])
            if current.revision != expected_revision or state not in allowed[current.state]:
                raise CatalogError("Tuner reservation state changed or transition is invalid.")
            if state == TunerReservationState.recording and not (
                current.start_utc <= now.astimezone(timezone.utc) < current.end_utc
            ):
                raise CatalogError("A tuner recording can start only inside its scheduled window.")
            if state == TunerReservationState.missed and now.astimezone(timezone.utc) < current.end_utc:
                raise CatalogError("A scheduled recording cannot be marked missed before it ends.")
            updated = replace(
                current, state=state, revision=current.revision + 1,
                updated_at=now.astimezone(timezone.utc),
            )
            self._save_tuner_reservation(db, updated, expected_revision=current.revision)
            return updated

    def _save_tuner_reservation(
        self, db: sqlite3.Connection, reservation: TunerRecordingReservation,
        *, expected_revision: int,
    ) -> None:
        cursor = db.execute(
            "UPDATE media_tuner_reservations SET state=?,revision=?,payload=? "
            "WHERE workflow_job_id=? AND principal_scope=? AND revision=?",
            (reservation.state.value, reservation.revision,
             json.dumps(reservation.to_dict(), sort_keys=True, separators=(",", ":")),
             reservation.workflow_job_id, reservation.principal_scope, expected_revision),
        )
        if cursor.rowcount != 1:
            raise CatalogError("Tuner reservation changed concurrently.")

    @staticmethod
    def _decode_tuner_reservation(payload: str) -> TunerRecordingReservation:
        try:
            return TunerRecordingReservation.from_dict(json.loads(payload))
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored tuner reservation is malformed.") from exc

    def create_media_workflow_job(self, job: MediaWorkflowJob) -> MediaWorkflowJob:
        """Persist or return one idempotent, principal-scoped workflow run."""
        if job.state != MediaWorkflowJobState.planned or job.revision != 0 or job.checkpoints:
            raise CatalogError("New media workflow jobs must be unstarted and planned.")
        now = datetime.now(timezone.utc)
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_workflow_jobs WHERE idempotency_key=?",
                (job.idempotency_key,),
            ).fetchone()
            if row is not None:
                existing = self._decode_media_workflow_job(row[0])
                if (
                    existing.job_id != job.job_id
                    or existing.principal_scope != job.principal_scope
                    or existing.trigger_key != job.trigger_key
                    or existing.workflow != job.workflow
                ):
                    raise CatalogError("Media workflow idempotency key conflicts with stored job.")
                return existing
            persisted = replace(job, updated_at=now)
            db.execute(
                "INSERT INTO media_workflow_jobs"
                "(job_id,idempotency_key,principal_scope,state,revision,updated_at,payload) "
                "VALUES (?,?,?,?,?,?,?)",
                (persisted.job_id, persisted.idempotency_key, persisted.principal_scope,
                 persisted.state.value, persisted.revision, persisted.updated_at.isoformat(),
                 json.dumps(persisted.to_dict(), sort_keys=True, separators=(",", ":"))),
            )
            return persisted

    def get_media_workflow_job(self, job_id: str) -> MediaWorkflowJob | None:
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT payload FROM media_workflow_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
        return None if row is None else self._decode_media_workflow_job(row[0])

    def list_media_workflow_jobs(
        self, *, principal_scope: str, limit: int = 100,
        state: MediaWorkflowJobState | None = None,
    ) -> list[MediaWorkflowJob]:
        """List durable jobs for exactly one owner, newest update first."""
        if not principal_scope.strip() or not 1 <= limit <= 500:
            raise ValueError("Workflow owner and a limit from 1 to 500 are required.")
        query = "SELECT payload FROM media_workflow_jobs WHERE principal_scope=?"
        params: list[object] = [principal_scope]
        if state is not None:
            if not isinstance(state, MediaWorkflowJobState):
                raise ValueError("Workflow state filter is invalid.")
            query += " AND state=?"
            params.append(state.value)
        query += " ORDER BY updated_at DESC,job_id LIMIT ?"
        params.append(limit)
        with closing(self._connect()) as db:
            rows = db.execute(query, params).fetchall()
        return [self._decode_media_workflow_job(row[0]) for row in rows]

    def acquire_media_workflow_lease(
        self, job_id: str, *, owner_id: str, lease_seconds: int = 60,
        at: datetime | None = None,
    ) -> bool:
        """Claim one runnable job or renew this same worker's live claim."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Workflow lease time must include a timezone.")
        if not owner_id.strip() or not 5 <= lease_seconds <= 3600:
            raise ValueError("Workflow lease owner and duration are invalid.")
        now_utc = now.astimezone(timezone.utc)
        until_text = (now_utc + timedelta(seconds=lease_seconds)).isoformat()
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            job_row = db.execute(
                "SELECT state FROM media_workflow_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
            if job_row is None or job_row[0] not in {
                MediaWorkflowJobState.planned.value, MediaWorkflowJobState.running.value,
            }:
                return False
            lease = db.execute(
                "SELECT owner_id,lease_until,revision FROM media_workflow_worker_leases WHERE job_id=?",
                (job_id,),
            ).fetchone()
            if lease is not None:
                current_owner, current_until, revision = lease
                if current_owner != owner_id and datetime.fromisoformat(current_until) > now_utc:
                    return False
                db.execute(
                    "UPDATE media_workflow_worker_leases SET owner_id=?,lease_until=?,revision=? "
                    "WHERE job_id=? AND revision=?",
                    (owner_id, until_text, revision + 1, job_id, revision),
                )
            else:
                db.execute(
                    "INSERT INTO media_workflow_worker_leases(job_id,owner_id,lease_until,revision) "
                    "VALUES (?,?,?,0)",
                    (job_id, owner_id, until_text),
                )
            return True

    def renew_media_workflow_lease(
        self, job_id: str, *, owner_id: str, lease_seconds: int = 60,
        at: datetime | None = None,
    ) -> bool:
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Workflow lease time must include a timezone.")
        if not owner_id.strip() or not 5 <= lease_seconds <= 3600:
            raise ValueError("Workflow lease owner and duration are invalid.")
        now_utc = now.astimezone(timezone.utc)
        with closing(self._connect()) as db, db:
            cursor = db.execute(
                "UPDATE media_workflow_worker_leases SET lease_until=?,revision=revision+1 "
                "WHERE job_id=? AND owner_id=? AND lease_until>?",
                ((now_utc + timedelta(seconds=lease_seconds)).isoformat(),
                 job_id, owner_id, now_utc.isoformat()),
            )
            return cursor.rowcount == 1

    def release_media_workflow_lease(self, job_id: str, *, owner_id: str) -> bool:
        if not owner_id.strip():
            raise ValueError("Workflow lease owner is required.")
        with closing(self._connect()) as db, db:
            cursor = db.execute(
                "DELETE FROM media_workflow_worker_leases WHERE job_id=? AND owner_id=?",
                (job_id, owner_id),
            )
            return cursor.rowcount == 1

    def runnable_media_workflow_jobs(
        self, *, at: datetime | None = None, limit: int = 100,
    ) -> list[MediaWorkflowJob]:
        """Find due tuner jobs and checkpointed runs that need worker recovery.

        Expired scheduled tuner reservations become durably missed in the same
        transaction as this scan. Non-tuner planned work remains explicit
        dispatch; only already-running work is automatically recovered.
        """
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Workflow scheduler time must include a timezone.")
        if not 1 <= limit <= 500:
            raise ValueError("Workflow scheduler limit must be from 1 to 500.")
        now_text = now.astimezone(timezone.utc).isoformat()
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            expired_rows = db.execute(
                "SELECT payload FROM media_tuner_reservations "
                "WHERE state='scheduled' AND end_utc<=? ORDER BY end_utc LIMIT ?",
                (now_text, limit),
            ).fetchall()
            for (payload,) in expired_rows:
                reservation = self._decode_tuner_reservation(payload)
                missed = replace(
                    reservation, state=TunerReservationState.missed,
                    revision=reservation.revision + 1, updated_at=now.astimezone(timezone.utc),
                )
                self._save_tuner_reservation(
                    db, missed, expected_revision=reservation.revision,
                )
            rows = db.execute(
                "SELECT j.payload FROM media_workflow_jobs AS j "
                "LEFT JOIN media_tuner_reservations AS r ON r.workflow_job_id=j.job_id "
                "WHERE j.state='running' OR (j.state='planned' AND r.state='scheduled' "
                "AND r.start_utc<=? AND r.end_utc>?) "
                "ORDER BY j.updated_at,j.job_id LIMIT ?",
                (now_text, now_text, limit),
            ).fetchall()
        return [self._decode_media_workflow_job(row[0]) for row in rows]

    def checkpoint_media_workflow_job(
        self, job: MediaWorkflowJob, *, expected_revision: int,
    ) -> MediaWorkflowJob:
        """Compare-and-swap a durable step checkpoint to prevent worker races."""
        if job.revision != expected_revision + 1:
            raise CatalogError("Media workflow checkpoint revision must advance once.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_workflow_jobs WHERE job_id=?", (job.job_id,),
            ).fetchone()
            if row is None:
                raise CatalogError("Media workflow job is unavailable.")
            current = self._decode_media_workflow_job(row[0])
            if current.revision != expected_revision:
                raise CatalogError("Media workflow job was checkpointed by another worker.")
            if (
                current.idempotency_key != job.idempotency_key
                or current.principal_scope != job.principal_scope
                or current.trigger_key != job.trigger_key
                or current.workflow != job.workflow
            ):
                raise CatalogError("Media workflow job identity cannot change during execution.")
            allowed_transitions = {
                MediaWorkflowJobState.planned: {
                    MediaWorkflowJobState.running, MediaWorkflowJobState.cancelled,
                },
                MediaWorkflowJobState.running: {
                    MediaWorkflowJobState.running, MediaWorkflowJobState.partial,
                    MediaWorkflowJobState.failed, MediaWorkflowJobState.cancelled,
                    MediaWorkflowJobState.completed,
                },
                MediaWorkflowJobState.partial: {
                    MediaWorkflowJobState.planned, MediaWorkflowJobState.cancelled,
                },
                MediaWorkflowJobState.failed: {
                    MediaWorkflowJobState.planned, MediaWorkflowJobState.cancelled,
                },
                MediaWorkflowJobState.cancelled: set(),
                MediaWorkflowJobState.completed: set(),
            }
            if job.state not in allowed_transitions[current.state]:
                raise CatalogError("Media workflow job state transition is invalid.")
            if current.cancel_requested and not job.cancel_requested:
                raise CatalogError("A workflow cancellation request cannot be withdrawn.")
            if job.next_step < current.next_step:
                raise CatalogError("Media workflow job progress cannot move backwards.")
            cursor = db.execute(
                "UPDATE media_workflow_jobs SET state=?,revision=?,updated_at=?,payload=? "
                "WHERE job_id=? AND revision=?",
                (job.state.value, job.revision, job.updated_at.isoformat(),
                 json.dumps(job.to_dict(), sort_keys=True, separators=(",", ":")),
                 job.job_id, expected_revision),
            )
            if cursor.rowcount != 1:
                raise CatalogError("Media workflow job checkpoint lost a concurrent update.")
            return job

    def request_media_workflow_cancel(
        self, job_id: str, *, principal_scope: str, at: datetime | None = None,
    ) -> MediaWorkflowJob:
        """Request cancellation only inside the exact workflow owner scope."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Media workflow cancellation time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_workflow_jobs WHERE job_id=? AND principal_scope=?",
                (job_id, principal_scope),
            ).fetchone()
            if row is None:
                raise CatalogError("Media workflow job is unavailable in this principal scope.")
            current = self._decode_media_workflow_job(row[0])
            if current.state in {MediaWorkflowJobState.completed, MediaWorkflowJobState.cancelled}:
                return current
            requested = replace(
                current,
                cancel_requested=True,
                state=(current.state if current.state == MediaWorkflowJobState.running else MediaWorkflowJobState.cancelled),
                revision=current.revision + 1,
                updated_at=now.astimezone(timezone.utc),
            )
            cursor = db.execute(
                "UPDATE media_workflow_jobs SET revision=?,updated_at=?,payload=? "
                "WHERE job_id=? AND principal_scope=? AND revision=?",
                (requested.revision, requested.updated_at.isoformat(),
                 json.dumps(requested.to_dict(), sort_keys=True, separators=(",", ":")),
                 job_id, principal_scope, current.revision),
            )
            if cursor.rowcount != 1:
                raise CatalogError("Media workflow cancellation raced with another update.")
            reservation_row = db.execute(
                "SELECT payload FROM media_tuner_reservations "
                "WHERE workflow_job_id=? AND principal_scope=?",
                (job_id, principal_scope),
            ).fetchone()
            if reservation_row is not None:
                reservation = self._decode_tuner_reservation(reservation_row[0])
                should_release_tuner = reservation.state in {
                    TunerReservationState.scheduled, TunerReservationState.conflict,
                } or requested.state != MediaWorkflowJobState.running
                if should_release_tuner and reservation.state not in {
                    TunerReservationState.cancelled, TunerReservationState.completed,
                    TunerReservationState.missed,
                }:
                    released = replace(
                        reservation, state=TunerReservationState.cancelled,
                        revision=reservation.revision + 1,
                        updated_at=now.astimezone(timezone.utc),
                    )
                    self._save_tuner_reservation(
                        db, released, expected_revision=reservation.revision,
                    )
            return requested

    @staticmethod
    def _decode_media_workflow_job(payload: str) -> MediaWorkflowJob:
        try:
            return MediaWorkflowJob.from_dict(json.loads(payload))
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored media workflow job is malformed.") from exc

    @staticmethod
    def _validate_optimization_source_offer(
        db: sqlite3.Connection, job: OptimizationJob, *, at: datetime,
        require_fresh: bool,
    ) -> None:
        """Revalidate the source rendition and exact viewer grant for an encode."""
        if job.source_offer_id is None and job.source_grant_id is None:
            return  # Explicit local qualification jobs need no catalog authority.
        if job.source_offer_id is None or job.source_grant_id is None:
            raise OptimizationAuthorizationError("Optimization source offer and grant binding is incomplete.")
        row = db.execute("""
            SELECT o.payload,g.permissions,g.valid_from,g.valid_until,g.revoked_at
            FROM media_delivery_offers o
            JOIN media_offer_grants g
              ON g.principal_scope=o.principal_scope AND g.offer_id=o.offer_id
            WHERE o.principal_scope=? AND o.offer_id=? AND g.grant_id=?
        """, (job.principal_scope, job.source_offer_id, job.source_grant_id)).fetchone()
        if row is None:
            raise OptimizationAuthorizationError("Optimization source offer or viewer grant is unavailable.")
        try:
            offer = DeliveryOffer.from_dict(json.loads(row[0]))
            grant = OfferGrant(
                grant_id=job.source_grant_id, offer_id=job.source_offer_id,
                principal_scope=job.principal_scope,
                permissions=frozenset(json.loads(row[1])),
                valid_from=datetime.fromisoformat(row[2]) if row[2] else None,
                valid_until=datetime.fromisoformat(row[3]) if row[3] else None,
                revoked_at=datetime.fromisoformat(row[4]) if row[4] else None,
            )
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored optimization source offer or grant is malformed.") from exc
        evidence = offer.verified_readiness_evidence
        now = at.astimezone(timezone.utc)
        try:
            canonical_source = job.source_path.resolve(strict=True)
            source_path_hash = hashlib.sha256(str(canonical_source).encode()).hexdigest()
            catalog_item = db.execute(
                "SELECT source_revision,freshness FROM provider_media_items "
                "WHERE provider='jellyfin' AND principal_scope=? AND provider_item_id=?",
                (job.principal_scope, offer.provider_item_id),
            ).fetchone()
        except OSError as exc:
            raise CatalogError("Authorized optimization source is unavailable.") from exc
        fresh = True
        if require_fresh:
            cutoff = now - timedelta(minutes=5)
            fresh = (
                offer.observed_at.astimezone(timezone.utc) >= cutoff
                and evidence is not None
                and evidence.observed_at.astimezone(timezone.utc) >= cutoff
            )
        if (
            offer.provider != "jellyfin"
            or offer.readiness != OfferReadiness.ready
            or offer.principal_scope != job.principal_scope
            or offer.work_id != job.work_id
            or offer.source_revision != job.source_revision
            or evidence is None
            or evidence.kind != OfferEvidenceKind.destination_readback
            or evidence.source_revision != job.source_revision
            or evidence.provider_item_id != offer.provider_item_id
            or evidence.content_sha256 != job.source_sha256
            or evidence.destination_path_sha256 != source_path_hash
            or catalog_item is None
            or catalog_item[0] != job.source_revision
            or catalog_item[1] != CatalogFreshness.fresh.value
            or not fresh
            or not grant.allows_playback(offer, job.principal_scope, now)
        ):
            raise OptimizationAuthorizationError(
                "Optimization source is stale, unauthorized, or does not match the selected offer."
            )

    def create_optimization_job(
        self, job: OptimizationJob, *,
        required_policy_revision: tuple[str, str, int] | None = None,
    ) -> OptimizationJob:
        """Persist or return the idempotent optimization for one source and target."""
        now = datetime.now(timezone.utc)
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            if required_policy_revision is not None:
                policy_scope, policy_id, expected_revision = required_policy_revision
                row = db.execute(
                    "SELECT revision,payload FROM media_optimization_policies "
                    "WHERE principal_scope=? AND policy_id=?",
                    (policy_scope, policy_id),
                ).fetchone()
                if (
                    policy_scope != job.principal_scope or policy_id != job.policy_id
                    or row is None or int(row[0]) != expected_revision
                    or job.policy_revision != str(expected_revision)
                ):
                    raise CatalogError("Optimization policy changed before its job could be reserved.")
                try:
                    policy = OptimizationPolicy.from_dict(json.loads(row[1]))
                    canonical_source = job.source_path.resolve(strict=True)
                    source_is_allowed = any(
                        canonical_source.is_relative_to(root.resolve(strict=True))
                        for root in policy.allowed_source_roots
                    )
                except (OSError, TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                    raise CatalogError("Stored optimization policy or source path is invalid.") from exc
                if (
                    policy.principal_scope != job.principal_scope
                    or policy.policy_id != job.policy_id
                    or not source_is_allowed
                    or job.staging_root.resolve(strict=True) != policy.staging_root
                    or job.destination_root.resolve(strict=True) != policy.destination_root
                    or job.target_video_codec.casefold() != policy.target_video_codec.casefold()
                    or job.minimum_savings_fraction != policy.minimum_savings_fraction
                    or job.minimum_mean_vmaf != policy.minimum_mean_vmaf
                    or job.minimum_free_bytes != policy.minimum_free_bytes
                    or job.source_offer_id is None
                    or job.source_grant_id is None
                ):
                    raise CatalogError("Optimization job does not match its stored policy revision.")
                self._validate_optimization_source_offer(db, job, at=now, require_fresh=True)
                source_offer_row = db.execute(
                    "SELECT payload FROM media_delivery_offers "
                    "WHERE principal_scope=? AND offer_id=?",
                    (job.principal_scope, job.source_offer_id),
                ).fetchone()
                if source_offer_row is None:
                    raise CatalogError("Optimization policy source offer disappeared during planning.")
                source_offer = DeliveryOffer.from_dict(json.loads(source_offer_row[0]))
                if (
                    source_offer.video_codec.casefold() != policy.source_video_codec.casefold()
                    or (source_offer.width, source_offer.height) != (policy.source_width, policy.source_height)
                    or job.source_path.suffix.casefold() not in {".mp4", ".m4v"}
                ):
                    raise CatalogError("Optimization source rendition does not match the policy input profile.")
            row = db.execute(
                "SELECT payload FROM media_optimization_jobs WHERE idempotency_key=?",
                (job.idempotency_key,),
            ).fetchone()
            if row is not None:
                try:
                    existing = OptimizationJob.from_dict(json.loads(row[0]))
                except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                    raise CatalogError("Stored optimization job is malformed.") from exc
                if _optimization_job_identity(existing) != _optimization_job_identity(job):
                    raise CatalogError("Optimization idempotency key conflicts with an existing job.")
                if existing.state == OptimizationJobState.cancelled:
                    raise CatalogError("Optimization job was cancelled and cannot be retried.")
                if existing.cancel_requested:
                    raise CatalogError("Optimization job has a pending cancellation request.")
                self._ensure_optimization_reservation(db, existing, now=now)
                return existing
            if job.state != OptimizationJobState.planned:
                raise CatalogError("New optimization jobs must start in the planned state.")
            try:
                source_info = job.source_path.lstat()
            except OSError as exc:
                raise CatalogError("Optimization source is unavailable.") from exc
            if not stat.S_ISREG(source_info.st_mode) or source_info.st_size != job.expected_size_bytes:
                raise CatalogError("Optimization source changed before the job was persisted.")
            if job.source_offer_id is not None and required_policy_revision is None:
                self._validate_optimization_source_offer(db, job, at=now, require_fresh=True)
            persisted = replace(job, updated_at=now)
            self._save_optimization_job(db, persisted)
            self._ensure_optimization_reservation(db, persisted, now=now)
            return persisted

    def validate_optimization_source_authorization(
        self, job_id: str, *, at: datetime | None = None,
    ) -> None:
        """Check the persisted source grant immediately before filesystem publication."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization authorization time must include a timezone.")
        with closing(self._connect()) as db:
            job = self._load_optimization_job(db, job_id)
            self._validate_optimization_source_offer(
                db, job, at=now, require_fresh=False,
            )

    def get_optimization_job(self, job_id: str) -> OptimizationJob | None:
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT payload FROM media_optimization_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
        if row is None:
            return None
        try:
            return OptimizationJob.from_dict(json.loads(row[0]))
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored optimization job is malformed.") from exc

    def list_stale_optimization_jobs(
        self, *, before: datetime, limit: int = 100,
    ) -> list[OptimizationJob]:
        if before.tzinfo is None or before.utcoffset() is None:
            raise ValueError("Optimization recovery cutoff must include a timezone.")
        if not 1 <= limit <= 1000:
            raise ValueError("Optimization recovery batch must contain 1 to 1000 jobs.")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT payload FROM media_optimization_jobs WHERE state='running' "
                "AND updated_at<=? ORDER BY updated_at,job_id LIMIT ?",
                (before.astimezone(timezone.utc).isoformat(), limit),
            ).fetchall()
        try:
            return [OptimizationJob.from_dict(json.loads(row[0])) for row in rows]
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored optimization job is malformed.") from exc

    def list_runnable_optimization_jobs(
        self, *, stale_before: datetime, failed_before: datetime, limit: int = 10,
    ) -> list[OptimizationJob]:
        """Return bounded pending, retryable, qualified, and stale in-flight jobs."""
        for cutoff in (stale_before, failed_before):
            if cutoff.tzinfo is None or cutoff.utcoffset() is None:
                raise ValueError("Optimization queue cutoffs must include a timezone.")
        if not 1 <= limit <= 100:
            raise ValueError("Optimization batch must contain 1 to 100 jobs.")
        stale = stale_before.astimezone(timezone.utc).isoformat()
        failed = failed_before.astimezone(timezone.utc).isoformat()
        with closing(self._connect()) as db:
            rows = db.execute("""
                SELECT payload FROM media_optimization_jobs
                WHERE (cancel_requested=1 AND state!='running') OR state IN ('planned','qualified')
                   OR (state='failed' AND updated_at<=?)
                   OR (state='running' AND updated_at<=?)
                ORDER BY CASE state
                    WHEN 'qualified' THEN 0 WHEN 'planned' THEN 1
                    WHEN 'failed' THEN 2 ELSE 3 END,
                    updated_at,job_id
                LIMIT ?
            """, (failed, stale, limit)).fetchall()
        try:
            return [OptimizationJob.from_dict(json.loads(row[0])) for row in rows]
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored optimization queue job is malformed.") from exc

    def mark_optimization_running(
        self, job_id: str, *, at: datetime | None = None,
        recover_before: datetime | None = None,
    ) -> OptimizationJob:
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization job time must include a timezone.")
        if recover_before is not None and (recover_before.tzinfo is None or recover_before.utcoffset() is None):
            raise ValueError("Optimization recovery cutoff must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_optimization_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
            if row is None:
                raise CatalogError("Optimization job is unavailable.")
            try:
                job = OptimizationJob.from_dict(json.loads(row[0]))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored optimization job is malformed.") from exc
            stale_running = (
                job.state == OptimizationJobState.running and recover_before is not None
                and job.updated_at is not None
                and job.updated_at <= recover_before.astimezone(timezone.utc)
            )
            if job.state == OptimizationJobState.cancelled:
                raise CatalogError("Optimization job is cancelled and cannot run.")
            self._validate_optimization_source_offer(db, job, at=now, require_fresh=False)
            if job.cancel_requested:
                if job.state not in {
                    OptimizationJobState.failed, OptimizationJobState.running,
                    OptimizationJobState.qualified,
                }:
                    raise CatalogError("Optimization job cancellation must be cleaned up before it can run.")
                if job.state == OptimizationJobState.running and not stale_running:
                    raise CatalogError("Optimization cancellation is waiting for the active worker.")
                active = replace(
                    job, state=OptimizationJobState.running, attempts=job.attempts + 1,
                    assessment=None, candidate_sha256=None,
                    updated_at=now.astimezone(timezone.utc),
                )
                self._save_optimization_job(db, active)
                return active
            if job.state not in {OptimizationJobState.planned, OptimizationJobState.failed} and not stale_running:
                raise CatalogError("Optimization job is already active or terminal.")
            active = replace(
                job, state=OptimizationJobState.running, attempts=job.attempts + 1,
                assessment=None, candidate_sha256=None, error=None,
                updated_at=now.astimezone(timezone.utc),
            )
            self._save_optimization_job(db, active)
            return active

    def touch_optimization_running(
        self, job_id: str, *, at: datetime | None = None,
    ) -> OptimizationJob:
        """Renew the running timestamp so long encodes are not reclaimed as stale."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization heartbeat time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            job = self._load_optimization_job(db, job_id)
            if job.state != OptimizationJobState.running:
                raise CatalogError("Only a running optimization job can send a heartbeat.")
            self._validate_optimization_source_offer(db, job, at=now, require_fresh=False)
            active = replace(job, updated_at=now.astimezone(timezone.utc))
            self._save_optimization_job(db, active)
            return active

    def request_optimization_cancel(
        self, job_id: str, *, reason: str = "cancelled by operator",
        at: datetime | None = None,
    ) -> OptimizationJob:
        """Request cancellation of active work; retain capacity until cleanup finishes."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization cancellation time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            job = self._load_optimization_job(db, job_id)
            if job.state == OptimizationJobState.cancelled or job.cancel_requested:
                return job
            if job.state in {
                OptimizationJobState.published, OptimizationJobState.skipped,
                OptimizationJobState.rejected,
            }:
                raise CatalogError("Completed optimization jobs cannot be cancelled.")
            if job.state == OptimizationJobState.planned:
                try:
                    stage_info = job.staging_root.lstat()
                    dest_info = job.destination_root.lstat()
                    if not stat.S_ISDIR(stage_info.st_mode) or not stat.S_ISDIR(dest_info.st_mode):
                        raise CatalogError("Optimization roots are unsafe; cancellation cannot be recorded.")
                    candidate = job.staging_root.resolve(strict=True) / f".{job.job_id}.candidate.mp4"
                    destination = job.destination_root.resolve(strict=True).joinpath(
                        *Path(job.relative_destination).parts,
                    )
                    if any(path.exists() or path.is_symlink() for path in (candidate, destination)):
                        raise CatalogError("Optimization artifacts exist; cancellation cannot discard their state.")
                except CatalogError:
                    raise
                except OSError as exc:
                    raise CatalogError("Optimization roots are unavailable; cancellation cannot be recorded.") from exc
                cancelled = replace(
                    job, state=OptimizationJobState.cancelled,
                    error=(reason.strip() or "cancelled by operator")[:500],
                    updated_at=now.astimezone(timezone.utc),
                )
                self._save_optimization_job(db, cancelled)
                db.execute("DELETE FROM media_optimization_reservations WHERE job_id=?", (job_id,))
                return cancelled
            requested = replace(
                job, cancel_requested=True,
                error=(reason.strip() or "cancelled by operator")[:500],
                updated_at=now.astimezone(timezone.utc),
            )
            self._save_optimization_job(db, requested)
            return requested

    def finish_optimization_cancel(
        self, job_id: str, *, at: datetime | None = None,
    ) -> OptimizationJob:
        """Finalize a cancellation only after both staging and published output are absent."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization cancellation time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            job = self._load_optimization_job(db, job_id)
            if job.state == OptimizationJobState.cancelled:
                return job
            if not job.cancel_requested or job.state != OptimizationJobState.running:
                raise CatalogError("Optimization job has no pending cancellation request.")
            try:
                candidate = job.staging_root.resolve(strict=True) / f".{job.job_id}.candidate.mp4"
                destination = job.destination_root.resolve(strict=True).joinpath(
                    *Path(job.relative_destination).parts,
                )
                if any(path.exists() or path.is_symlink() for path in (candidate, destination)):
                    raise CatalogError("Optimization artifacts remain; cancellation cannot release capacity.")
            except CatalogError:
                raise
            except OSError as exc:
                raise CatalogError("Optimization roots are unavailable; cancellation cannot be finalized.") from exc
            cancelled = replace(
                job, state=OptimizationJobState.cancelled, cancel_requested=False,
                error=job.error or "cancelled by operator", updated_at=now.astimezone(timezone.utc),
            )
            self._save_optimization_job(db, cancelled)
            db.execute("DELETE FROM media_optimization_reservations WHERE job_id=?", (job_id,))
            return cancelled

    def cancel_planned_optimization_job(
        self, job_id: str, *, reason: str = "cancelled by operator",
        at: datetime | None = None,
    ) -> OptimizationJob:
        """Cancel never-started work only when neither staged nor published bytes exist."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization job time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            job = self._load_optimization_job(db, job_id)
            if job.state == OptimizationJobState.cancelled:
                return job
            if job.state != OptimizationJobState.planned or job.attempts:
                raise CatalogError("Only never-started optimization jobs can be cancelled.")
            try:
                stage_info = job.staging_root.lstat()
                destination_info = job.destination_root.lstat()
                if not stat.S_ISDIR(stage_info.st_mode) or not stat.S_ISDIR(destination_info.st_mode):
                    raise CatalogError("Optimization roots are unsafe; cancellation cannot be recorded.")
                candidate = job.staging_root.resolve(strict=True) / f".{job.job_id}.candidate.mp4"
                destination = job.destination_root.resolve(strict=True).joinpath(
                    *Path(job.relative_destination).parts,
                )
                if any(path.exists() or path.is_symlink() for path in (candidate, destination)):
                    raise CatalogError("Optimization artifacts exist; cancellation cannot discard their state.")
            except CatalogError:
                raise
            except OSError as exc:
                raise CatalogError("Optimization roots are unavailable; cancellation cannot be recorded.") from exc
            cancelled = replace(
                job, state=OptimizationJobState.cancelled,
                error=(reason.strip() or "cancelled by operator")[:500],
                updated_at=now.astimezone(timezone.utc),
            )
            self._save_optimization_job(db, cancelled)
            db.execute("DELETE FROM media_optimization_reservations WHERE job_id=?", (job_id,))
            return cancelled

    def record_optimization_assessment(
        self, job_id: str, assessment: dict[str, object], *,
        candidate_sha256: str | None = None, at: datetime | None = None,
    ) -> OptimizationJob:
        disposition = assessment.get("disposition")
        if disposition not in {"accepted", "skipped", "rejected"}:
            raise ValueError("Optimization assessment disposition is invalid.")
        if disposition == "accepted" and candidate_sha256 is None:
            raise ValueError("An accepted candidate requires a verified content hash.")
        if disposition != "accepted" and candidate_sha256 is not None:
            raise ValueError("A rejected or skipped candidate cannot be published.")
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization job time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            job = self._load_optimization_job(db, job_id)
            if job.state != OptimizationJobState.running:
                raise CatalogError("Only a running optimization job can record assessment.")
            self._validate_optimization_source_offer(db, job, at=now, require_fresh=False)
            if job.cancel_requested:
                raise CatalogError("Optimization job cancellation must be finalized before assessment.")
            try:
                source_info = job.source_path.lstat()
                if not stat.S_ISREG(source_info.st_mode) or source_info.st_size != job.expected_size_bytes:
                    raise CatalogError("Optimization source changed before assessment was recorded.")
                source_hash = hashlib.sha256()
                with job.source_path.open("rb") as stream:
                    for block in iter(lambda: stream.read(1024 * 1024), b""):
                        source_hash.update(block)
                if source_hash.hexdigest() != job.source_sha256:
                    raise CatalogError("Optimization source hash changed before assessment was recorded.")
            except CatalogError:
                raise
            except OSError as exc:
                raise CatalogError("Optimization source is unavailable during assessment.") from exc
            if disposition == "accepted":
                savings = assessment.get("size_savings_fraction")
                mean_vmaf = assessment.get("mean_vmaf")
                if (
                    isinstance(savings, bool) or not isinstance(savings, (float, int))
                    or not math.isfinite(savings) or savings < job.minimum_savings_fraction
                    or isinstance(mean_vmaf, bool) or not isinstance(mean_vmaf, (float, int))
                    or not math.isfinite(mean_vmaf) or mean_vmaf < job.minimum_mean_vmaf
                ):
                    raise CatalogError("Optimization assessment does not meet its persisted policy thresholds.")
                candidate = job.staging_root / f".{job.job_id}.candidate.mp4"
                try:
                    candidate_info = candidate.lstat()
                    if not stat.S_ISREG(candidate_info.st_mode) or candidate_info.st_size <= 0:
                        raise CatalogError("Optimization candidate is not a non-empty regular staging file.")
                    if candidate_info.st_size >= source_info.st_size:
                        raise CatalogError("Optimization candidate does not reduce source size.")
                    candidate_hash = hashlib.sha256()
                    with candidate.open("rb") as stream:
                        for block in iter(lambda: stream.read(1024 * 1024), b""):
                            candidate_hash.update(block)
                    measured_savings = 1 - candidate_info.st_size / source_info.st_size
                    if (
                        candidate_hash.hexdigest() != candidate_sha256
                        or abs(measured_savings - float(savings)) > 1e-6
                    ):
                        raise CatalogError("Optimization assessment does not match the staged candidate bytes.")
                except CatalogError:
                    raise
                except OSError as exc:
                    raise CatalogError("Staged optimization candidate is unavailable.") from exc
            state = {
                "accepted": OptimizationJobState.qualified,
                "skipped": OptimizationJobState.skipped,
                "rejected": OptimizationJobState.rejected,
            }[str(disposition)]
            assessed = replace(
                job, state=state, assessment=dict(assessment),
                candidate_sha256=candidate_sha256,
                updated_at=now.astimezone(timezone.utc),
            )
            self._save_optimization_job(db, assessed)
            if disposition in {"skipped", "rejected"}:
                db.execute("DELETE FROM media_optimization_reservations WHERE job_id=?", (job_id,))
            return assessed

    def mark_optimization_published(
        self, job_id: str, *, at: datetime | None = None,
    ) -> OptimizationJob:
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization job time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            job = self._load_optimization_job(db, job_id)
            if job.state == OptimizationJobState.published:
                return job
            if job.state != OptimizationJobState.qualified or job.candidate_sha256 is None:
                raise CatalogError("Only a qualified candidate can be published.")
            self._validate_optimization_source_offer(db, job, at=now, require_fresh=False)
            try:
                root_info = job.destination_root.lstat()
                if not stat.S_ISDIR(root_info.st_mode):
                    raise CatalogError("Optimization destination root is unsafe.")
                destination_root = job.destination_root.resolve(strict=True)
                destination = destination_root.joinpath(*Path(job.relative_destination).parts)
                current = destination_root
                for component in Path(job.relative_destination).parts:
                    current = current / component
                    info = current.lstat()
                    if current == destination:
                        if not stat.S_ISREG(info.st_mode) or info.st_size > job.expected_size_bytes:
                            raise CatalogError("Published optimization output is not a regular, bounded file.")
                    elif not stat.S_ISDIR(info.st_mode):
                        raise CatalogError("Optimization destination path contains an unsafe component.")
                digest = hashlib.sha256()
                with destination.open("rb") as stream:
                    for block in iter(lambda: stream.read(1024 * 1024), b""):
                        digest.update(block)
                if digest.hexdigest() != job.candidate_sha256:
                    raise CatalogError("Published optimization output does not match its qualified hash.")
            except CatalogError:
                raise
            except OSError as exc:
                raise CatalogError("Published optimization output is unavailable.") from exc
            published = replace(
                job, state=OptimizationJobState.published, cancel_requested=False,
                error=None, updated_at=now.astimezone(timezone.utc),
            )
            self._save_optimization_job(db, published)
            reservation = db.execute(
                "UPDATE media_optimization_reservations SET reserved_bytes=?,state='committed' "
                "WHERE job_id=?", (destination.stat().st_size, job_id),
            )
            if reservation.rowcount != 1:
                raise CatalogError("Published optimization job has no capacity reservation.")
            return published

    def publish_optimization_offer(
        self,
        job_id: str,
        evidence: OfferEvidence,
        offer: DeliveryOffer,
        grant: OfferGrant,
        *,
        at: datetime | None = None,
    ) -> OptimizationJob:
        """Publish an optimized rendition only after matching provider readback.

        File publication and capacity accounting happen in the optimization
        worker. This transaction makes the verified rendition discoverable to
        a viewer only after the provider has indexed and served the exact file.
        """
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization offer publication time must include a timezone.")
        if (
            evidence.kind != OfferEvidenceKind.destination_readback
            or offer.readiness != OfferReadiness.ready
            or offer.verified_readiness_evidence != evidence
            or offer.observed_at != evidence.observed_at
            or grant.offer_id != offer.offer_id
            or grant.principal_scope != offer.principal_scope
            or "playback.read" not in grant.permissions
            or not grant.allows_playback(offer, offer.principal_scope, now)
            or offer.provider != "jellyfin"
            or not evidence.reference.startswith(f"jellyfin:{offer.provider_item_id}:")
            or evidence.provider_item_id != offer.provider_item_id
            or evidence.video_codec != offer.video_codec.casefold()
            or evidence.width != offer.width or evidence.height != offer.height
        ):
            raise CatalogError("Ready offer, readback, and viewer grant do not agree.")
        payload = json.dumps(offer.to_dict(), sort_keys=True, separators=(",", ":"))
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            job = self._load_optimization_job(db, job_id)
            if job.state != OptimizationJobState.published or job.candidate_sha256 is None:
                raise CatalogError("Only a published optimization can create a ready offer.")
            self._validate_optimization_source_offer(db, job, at=now, require_fresh=False)
            try:
                destination_root = job.destination_root.resolve(strict=True)
                destination = destination_root.joinpath(*Path(job.relative_destination).parts)
                current = destination_root
                for component in Path(job.relative_destination).parts:
                    current = current / component
                    info = current.lstat()
                    if current == destination:
                        if not stat.S_ISREG(info.st_mode):
                            raise CatalogError("Published optimization output is not a regular file.")
                    elif not stat.S_ISDIR(info.st_mode):
                        raise CatalogError("Optimization destination path contains an unsafe component.")
                canonical_destination = destination.resolve(strict=True)
                digest = hashlib.sha256()
                with destination.open("rb") as stream:
                    for block in iter(lambda: stream.read(1024 * 1024), b""):
                        digest.update(block)
                path_digest = hashlib.sha256(str(canonical_destination).encode()).hexdigest()
            except CatalogError:
                raise
            except OSError as exc:
                raise CatalogError("Published optimization output is unavailable for readback.") from exc
            if (
                evidence.source_revision != job.source_revision
                or offer.source_revision != job.source_revision
                or offer.work_id != job.work_id
                or offer.principal_scope != job.principal_scope
                or evidence.content_sha256 != digest.hexdigest()
                or digest.hexdigest() != job.candidate_sha256
                or evidence.destination_path_sha256 != path_digest
            ):
                raise CatalogError("Destination readback does not match the published optimization.")

            existing_offer = db.execute(
                "SELECT payload FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?",
                (offer.principal_scope, offer.offer_id),
            ).fetchone()
            existing_grant = db.execute(
                "SELECT permissions,valid_from,valid_until,revoked_at FROM media_offer_grants "
                "WHERE principal_scope=? AND grant_id=? AND offer_id=?",
                (grant.principal_scope, grant.grant_id, grant.offer_id),
            ).fetchone()
            grant_payload = (
                json.dumps(sorted(grant.permissions)),
                grant.valid_from.astimezone(timezone.utc).isoformat() if grant.valid_from else None,
                grant.valid_until.astimezone(timezone.utc).isoformat() if grant.valid_until else None,
                grant.revoked_at.astimezone(timezone.utc).isoformat() if grant.revoked_at else None,
            )
            if existing_offer is not None:
                if existing_offer[0] == payload and existing_grant is not None and tuple(existing_grant) == grant_payload:
                    return job
                raise CatalogError("Optimization offer conflicts with an existing offer or grant.")
            db.execute(
                "INSERT INTO media_delivery_offers "
                "(principal_scope,offer_id,work_id,observed_at,payload) VALUES (?,?,?,?,?)",
                (
                    offer.principal_scope, offer.offer_id, offer.work_id,
                    offer.observed_at.astimezone(timezone.utc).isoformat(), payload,
                ),
            )
            try:
                db.execute(
                    "INSERT INTO media_offer_grants "
                    "(principal_scope,grant_id,offer_id,permissions,valid_from,valid_until,revoked_at) "
                    "VALUES (?,?,?,?,?,?,?)",
                    (grant.principal_scope, grant.grant_id, grant.offer_id, *grant_payload),
                )
            except sqlite3.IntegrityError as exc:
                raise CatalogError("Optimization offer grant identity is already in use.") from exc
            return job

    def mark_optimization_failed(
        self, job_id: str, error: str, *, at: datetime | None = None,
    ) -> OptimizationJob:
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization job time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            job = self._load_optimization_job(db, job_id)
            if job.state not in {OptimizationJobState.running, OptimizationJobState.qualified}:
                raise CatalogError("Only active optimization jobs can fail.")
            failed = replace(
                job, state=OptimizationJobState.failed,
                error=(error.strip() or "optimization failed")[:500],
                updated_at=now.astimezone(timezone.utc),
            )
            self._save_optimization_job(db, failed)
            return failed

    def reject_optimization_authorization(
        self, job_id: str, *, at: datetime | None = None,
    ) -> OptimizationJob:
        """Stop permanently unauthorized source work and release unused capacity."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization authorization time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            job = self._load_optimization_job(db, job_id)
            if job.state == OptimizationJobState.rejected:
                return job
            if job.state not in {
                OptimizationJobState.planned, OptimizationJobState.running,
                OptimizationJobState.qualified, OptimizationJobState.failed,
            }:
                raise CatalogError("Only unfinished optimization work can be rejected for authorization.")
            destination = job.destination_root.resolve(strict=True).joinpath(
                *Path(job.relative_destination).parts,
            )
            preserve_reservation = False
            current = job.destination_root.resolve(strict=True)
            for component in Path(job.relative_destination).parts:
                current = current / component
                try:
                    info = current.lstat()
                except FileNotFoundError:
                    break
                if current == destination:
                    if not stat.S_ISREG(info.st_mode):
                        raise CatalogError("Unauthorized optimization destination is unsafe.")
                    preserve_reservation = True
                elif not stat.S_ISDIR(info.st_mode):
                    raise CatalogError("Unauthorized optimization path contains an unsafe component.")
            denied = replace(
                job, state=OptimizationJobState.rejected, cancel_requested=False,
                assessment={
                    "disposition": "rejected",
                    "reasons": ["source_playback_authorization_unavailable"],
                },
                error="Source playback authorization expired, was revoked, or no longer matches the offer.",
                updated_at=now.astimezone(timezone.utc),
            )
            self._save_optimization_job(db, denied)
            if not preserve_reservation:
                db.execute("DELETE FROM media_optimization_reservations WHERE job_id=?", (job_id,))
            return denied

    def _load_optimization_job(self, db: sqlite3.Connection, job_id: str) -> OptimizationJob:
        row = db.execute(
            "SELECT payload FROM media_optimization_jobs WHERE job_id=?", (job_id,),
        ).fetchone()
        if row is None:
            raise CatalogError("Optimization job is unavailable.")
        try:
            return OptimizationJob.from_dict(json.loads(row[0]))
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored optimization job is malformed.") from exc

    @staticmethod
    def _save_optimization_job(db: sqlite3.Connection, job: OptimizationJob) -> None:
        payload = json.dumps(job.to_dict(), sort_keys=True, separators=(",", ":"))
        db.execute("""
            INSERT INTO media_optimization_jobs
                (job_id,idempotency_key,principal_scope,work_id,state,cancel_requested,updated_at,payload)
            VALUES (?,?,?,?,?,?,?,?)
            ON CONFLICT(job_id) DO UPDATE SET
                state=excluded.state,cancel_requested=excluded.cancel_requested,
                updated_at=excluded.updated_at,payload=excluded.payload
        """, (
            job.job_id, job.idempotency_key, job.principal_scope, job.work_id,
            job.state.value, int(job.cancel_requested),
            (job.updated_at or datetime.now(timezone.utc)).isoformat(), payload,
        ))

    def put_placement_policy(
        self,
        policy: PlacementPolicy,
        *,
        expected_revision: int | None = None,
        at: datetime | None = None,
    ) -> int:
        """Create or compare-and-swap one viewer-scoped placement policy."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Placement policy time must include a timezone.")
        if expected_revision is not None and expected_revision < 1:
            raise ValueError("Expected placement policy revision must be positive.")
        payload = json.dumps(policy.to_dict(), sort_keys=True, separators=(",", ":"))
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT revision FROM media_placement_policies WHERE principal_scope=? AND policy_id=?",
                (policy.principal_scope, policy.policy_id),
            ).fetchone()
            if row is None:
                if expected_revision is not None:
                    raise CatalogError("Placement policy changed or is unavailable.")
                revision = 1
                db.execute(
                    "INSERT INTO media_placement_policies "
                    "(principal_scope,policy_id,revision,updated_at,payload) VALUES (?,?,?,?,?)",
                    (policy.principal_scope, policy.policy_id, revision,
                     now.astimezone(timezone.utc).isoformat(), payload),
                )
            else:
                current_revision = int(row[0])
                if expected_revision is None or expected_revision != current_revision:
                    raise CatalogError("Placement policy changed or is unavailable.")
                revision = current_revision + 1
                db.execute(
                    "UPDATE media_placement_policies SET revision=?,updated_at=?,payload=? "
                    "WHERE principal_scope=? AND policy_id=? AND revision=?",
                    (revision, now.astimezone(timezone.utc).isoformat(), payload,
                     policy.principal_scope, policy.policy_id, current_revision),
                )
                if db.execute("SELECT changes()").fetchone()[0] != 1:
                    raise CatalogError("Placement policy changed during update.")
        return revision

    def get_placement_policy(
        self, principal_scope: str, policy_id: str,
    ) -> tuple[PlacementPolicy, int] | None:
        """Read one policy and revision without crossing the viewer scope."""
        if not principal_scope.strip() or not policy_id.strip():
            return None
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT revision,payload FROM media_placement_policies "
                "WHERE principal_scope=? AND policy_id=?",
                (principal_scope, policy_id),
            ).fetchone()
        if row is None:
            return None
        try:
            policy = PlacementPolicy.from_dict(json.loads(row[1]))
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored placement policy is malformed.") from exc
        if policy.principal_scope != principal_scope or policy.policy_id != policy_id:
            raise CatalogError("Stored placement policy identity is inconsistent.")
        return policy, int(row[0])

    def list_placement_policies(self, principal_scope: str) -> tuple[tuple[PlacementPolicy, int], ...]:
        """List policies visible to exactly one principal scope."""
        if not principal_scope.strip():
            return ()
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT policy_id,revision,payload FROM media_placement_policies "
                "WHERE principal_scope=? ORDER BY policy_id",
                (principal_scope,),
            ).fetchall()
        policies = []
        for policy_id, revision, payload in rows:
            try:
                policy = PlacementPolicy.from_dict(json.loads(payload))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored placement policy is malformed.") from exc
            if policy.principal_scope != principal_scope or policy.policy_id != policy_id:
                raise CatalogError("Stored placement policy identity is inconsistent.")
            policies.append((policy, int(revision)))
        return tuple(policies)

    def put_optimization_policy(
        self,
        policy: OptimizationPolicy,
        *,
        expected_revision: int | None = None,
        at: datetime | None = None,
    ) -> int:
        """Create or compare-and-swap one viewer-scoped optimization policy."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Optimization policy time must include a timezone.")
        if expected_revision is not None and expected_revision < 1:
            raise ValueError("Expected optimization policy revision must be positive.")
        payload = json.dumps(policy.to_dict(), sort_keys=True, separators=(",", ":"))
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT revision FROM media_optimization_policies WHERE principal_scope=? AND policy_id=?",
                (policy.principal_scope, policy.policy_id),
            ).fetchone()
            if row is None:
                if expected_revision is not None:
                    raise CatalogError("Optimization policy changed or is unavailable.")
                revision = 1
                db.execute(
                    "INSERT INTO media_optimization_policies "
                    "(principal_scope,policy_id,revision,updated_at,payload) VALUES (?,?,?,?,?)",
                    (policy.principal_scope, policy.policy_id, revision,
                     now.astimezone(timezone.utc).isoformat(), payload),
                )
            else:
                current = int(row[0])
                if expected_revision is None or expected_revision != current:
                    raise CatalogError("Optimization policy changed or is unavailable.")
                revision = current + 1
                db.execute(
                    "UPDATE media_optimization_policies SET revision=?,updated_at=?,payload=? "
                    "WHERE principal_scope=? AND policy_id=? AND revision=?",
                    (revision, now.astimezone(timezone.utc).isoformat(), payload,
                     policy.principal_scope, policy.policy_id, current),
                )
                if db.execute("SELECT changes()").fetchone()[0] != 1:
                    raise CatalogError("Optimization policy changed during update.")
        return revision

    def get_optimization_policy(
        self, principal_scope: str, policy_id: str,
    ) -> tuple[OptimizationPolicy, int] | None:
        if not principal_scope.strip() or not policy_id.strip():
            return None
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT revision,payload FROM media_optimization_policies "
                "WHERE principal_scope=? AND policy_id=?", (principal_scope, policy_id),
            ).fetchone()
        if row is None:
            return None
        try:
            policy = OptimizationPolicy.from_dict(json.loads(row[1]))
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored optimization policy is malformed.") from exc
        if policy.principal_scope != principal_scope or policy.policy_id != policy_id:
            raise CatalogError("Stored optimization policy identity is inconsistent.")
        return policy, int(row[0])

    def list_optimization_policies(
        self, principal_scope: str,
    ) -> tuple[tuple[OptimizationPolicy, int], ...]:
        if not principal_scope.strip():
            return ()
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT policy_id,revision,payload FROM media_optimization_policies "
                "WHERE principal_scope=? ORDER BY policy_id", (principal_scope,),
            ).fetchall()
        policies = []
        for policy_id, revision, payload in rows:
            try:
                policy = OptimizationPolicy.from_dict(json.loads(payload))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored optimization policy is malformed.") from exc
            if policy.principal_scope != principal_scope or policy.policy_id != policy_id:
                raise CatalogError("Stored optimization policy identity is inconsistent.")
            policies.append((policy, int(revision)))
        return tuple(policies)

    def create_placement_job(self, job: PlacementJob) -> PlacementJob:
        """Persist or retrieve the idempotent job for one source-to-target copy."""
        return self.create_placement_jobs((job,))[0]

    def create_placement_jobs(
        self,
        jobs: Iterable[PlacementJob],
        *,
        required_policy_revision: tuple[str, str, int] | None = None,
    ) -> tuple[PlacementJob, ...]:
        """Atomically persist an idempotent placement batch and reserve capacity.

        Every source, grant and destination reservation is validated in one
        write transaction. If any member fails validation or exceeds capacity,
        no new job from the batch is committed.
        """
        batch = tuple(jobs)
        if not batch:
            return ()
        keys = [job.idempotency_key for job in batch]
        if len(keys) != len(set(keys)):
            raise CatalogError("Placement batch repeats an idempotency key.")
        now = datetime.now(timezone.utc)
        persisted_jobs: list[PlacementJob] = []
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            if required_policy_revision is not None:
                policy_scope, policy_id, expected_revision = required_policy_revision
                if not batch or any(job.principal_scope != policy_scope for job in batch):
                    raise CatalogError("Placement policy scope does not match its job batch.")
                row = db.execute(
                    "SELECT revision FROM media_placement_policies "
                    "WHERE principal_scope=? AND policy_id=?",
                    (policy_scope, policy_id),
                ).fetchone()
                if row is None or int(row[0]) != expected_revision:
                    raise CatalogError("Placement policy changed before its jobs could be reserved.")
            for job in batch:
                row = db.execute(
                    "SELECT payload FROM media_placement_jobs WHERE idempotency_key=?",
                    (job.idempotency_key,),
                ).fetchone()
                if row is not None:
                    try:
                        existing = PlacementJob.from_dict(json.loads(row[0]))
                    except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                        raise CatalogError("Stored placement job is malformed.") from exc
                    if existing.state == PlacementJobState.cancelled:
                        raise CatalogError("Placement job was cancelled and cannot be retried.")
                    if existing.state == PlacementJobState.evicted:
                        reactivated_identity = replace(
                            existing, source_grant_id=job.source_grant_id,
                            source_path=job.source_path,
                        )
                        if _placement_job_identity(reactivated_identity) != _placement_job_identity(job):
                            raise CatalogError("Placement idempotency key conflicts with an evicted job.")
                        revived = replace(
                            reactivated_identity, state=PlacementJobState.planned,
                            copy_receipt=None, readback_evidence=None,
                            error=None, updated_at=now,
                        )
                        self._validate_placement_source_offer(db, revived, at=now)
                        self._ensure_placement_reservation(db, revived, now=now)
                        self._save_placement_job(db, revived)
                        persisted_jobs.append(revived)
                    else:
                        if _placement_job_identity(existing) != _placement_job_identity(job):
                            raise CatalogError("Placement idempotency key conflicts with an existing job.")
                        self._validate_placement_source_offer(db, existing, at=now)
                        self._ensure_placement_reservation(db, existing, now=now)
                        persisted_jobs.append(existing)
                    continue
                if job.state != PlacementJobState.planned:
                    raise CatalogError("New placement jobs must start in the planned state.")
                try:
                    source_info = job.source_path.lstat()
                except OSError as exc:
                    raise CatalogError("Placement source is unavailable while reserving capacity.") from exc
                if (
                    not stat.S_ISREG(source_info.st_mode)
                    or source_info.st_size != job.expected_size_bytes
                    or source_info.st_size > job.max_bytes
                ):
                    raise CatalogError("Placement source size changed before capacity reservation.")
                self._validate_placement_source_offer(db, job, at=now)
                persisted = replace(job, updated_at=now)
                payload = json.dumps(persisted.to_dict(), sort_keys=True, separators=(",", ":"))
                db.execute("""
                    INSERT INTO media_placement_jobs
                        (job_id,idempotency_key,principal_scope,work_id,state,updated_at,payload)
                    VALUES (?,?,?,?,?,?,?)
                """, (
                    persisted.job_id, persisted.idempotency_key, persisted.principal_scope,
                    persisted.work_id, persisted.state.value, now.isoformat(), payload,
                ))
                self._ensure_placement_reservation(db, persisted, now=now)
                persisted_jobs.append(persisted)
        return tuple(persisted_jobs)

    def configure_placement_capacity(
        self,
        destination_root: str | Path,
        *,
        capacity_bytes: int,
        minimum_free_bytes: int = 0,
        at: datetime | None = None,
    ) -> None:
        """Set the managed placement budget for one real destination volume."""
        root = Path(destination_root)
        if capacity_bytes <= 0 or not 0 <= minimum_free_bytes < capacity_bytes:
            raise ValueError("Placement capacity and free-space reserve are invalid.")
        try:
            info = root.lstat()
            if not stat.S_ISDIR(info.st_mode):
                raise ValueError("Placement capacity root must be a real directory.")
            canonical_root = str(root.resolve(strict=True))
        except OSError as exc:
            raise ValueError("Placement capacity root must be an existing directory.") from exc
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Placement capacity time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT (SELECT COALESCE(SUM(reserved_bytes),0) FROM media_placement_reservations "
                "WHERE destination_root=?) + (SELECT COALESCE(SUM(reserved_bytes),0) "
                "FROM media_optimization_reservations WHERE destination_root=?) + "
                "COALESCE((SELECT unmanaged_bytes FROM media_placement_inventory WHERE destination_root=?),0)",
                (canonical_root, canonical_root, canonical_root),
            ).fetchone()
            reserved = int(row[0])
            if reserved > capacity_bytes - minimum_free_bytes:
                raise CatalogError("New placement capacity is below existing reservations.")
            db.execute("""
                INSERT INTO media_placement_capacity
                    (destination_root,capacity_bytes,minimum_free_bytes,updated_at)
                VALUES (?,?,?,?)
                ON CONFLICT(destination_root) DO UPDATE SET
                    capacity_bytes=excluded.capacity_bytes,
                    minimum_free_bytes=excluded.minimum_free_bytes,
                    updated_at=excluded.updated_at
            """, (
                canonical_root, capacity_bytes, minimum_free_bytes,
                now.astimezone(timezone.utc).isoformat(),
            ))

    def reconcile_placement_capacity(
        self,
        destination_root: str | Path,
        *,
        max_files: int = 1_000_000,
        at: datetime | None = None,
    ) -> dict[str, int]:
        """Measure pre-existing files, excluding hash-verified managed outputs.

        Symlinks and special files fail the scan. The bounded scan is read-only;
        its snapshot is published only after the complete directory walk.
        """
        if not 1 <= max_files <= 10_000_000:
            raise ValueError("Capacity inventory file limit is outside the supported range.")
        root = Path(destination_root)
        try:
            root_info = root.lstat()
            if not stat.S_ISDIR(root_info.st_mode):
                raise CatalogError("Capacity inventory root must be a real directory.")
            canonical_root = root.resolve(strict=True)
        except OSError as exc:
            raise CatalogError("Capacity inventory root is unavailable.") from exc
        checked_at = at or datetime.now(timezone.utc)
        if checked_at.tzinfo is None or checked_at.utcoffset() is None:
            raise ValueError("Capacity inventory time must include a timezone.")
        with closing(self._connect()) as db:
            configured = db.execute(
                "SELECT 1 FROM media_placement_capacity WHERE destination_root=?",
                (str(canonical_root),),
            ).fetchone()
            if configured is None:
                raise CatalogError("Capacity inventory requires a configured destination budget.")
            managed = self._managed_capacity_outputs(db, str(canonical_root))

        unmanaged_bytes = 0
        file_count = 0
        pending = [canonical_root]
        while pending:
            directory = pending.pop()
            try:
                directory_info = directory.lstat()
                if not stat.S_ISDIR(directory_info.st_mode):
                    raise CatalogError("Capacity inventory encountered an unsafe directory.")
                with os.scandir(directory) as entries:
                    for entry in entries:
                        path = Path(entry.path)
                        info = entry.stat(follow_symlinks=False)
                        if stat.S_ISLNK(info.st_mode):
                            raise CatalogError("Capacity inventory does not follow symbolic links.")
                        if stat.S_ISDIR(info.st_mode):
                            pending.append(path)
                            continue
                        if not stat.S_ISREG(info.st_mode):
                            raise CatalogError("Capacity inventory found a non-regular file.")
                        file_count += 1
                        if file_count > max_files:
                            raise CatalogError("Capacity inventory exceeds its configured file limit.")
                        relative = path.relative_to(canonical_root).as_posix()
                        expected_hash = managed.get(relative)
                        stable, digest = _stable_file_fingerprint(path, hash_content=expected_hash is not None)
                        if expected_hash is not None and digest == expected_hash:
                            continue
                        unmanaged_bytes += stable.st_size
            except CatalogError:
                raise
            except OSError as exc:
                raise CatalogError("Capacity inventory changed or became unavailable during its scan.") from exc

        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            db.execute(
                "INSERT INTO media_placement_inventory "
                "(destination_root,unmanaged_bytes,file_count,observed_at) VALUES (?,?,?,?) "
                "ON CONFLICT(destination_root) DO UPDATE SET "
                "unmanaged_bytes=excluded.unmanaged_bytes,file_count=excluded.file_count,observed_at=excluded.observed_at",
                (
                    str(canonical_root), unmanaged_bytes, file_count,
                    checked_at.astimezone(timezone.utc).isoformat(),
                ),
            )
        usage = self.placement_capacity_usage(canonical_root)
        assert usage is not None
        return usage

    @staticmethod
    def _managed_capacity_outputs(
        db: sqlite3.Connection, destination_root: str,
    ) -> dict[str, str]:
        managed: dict[str, str] = {}
        rows = db.execute(
            "SELECT j.payload FROM media_placement_jobs j "
            "JOIN media_placement_reservations r ON r.job_id=j.job_id "
            "WHERE r.destination_root=? AND r.state='committed'",
            (destination_root,),
        ).fetchall()
        for (payload,) in rows:
            try:
                job = PlacementJob.from_dict(json.loads(payload))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored placement job is malformed during capacity inventory.") from exc
            if (
                job.state in {
                    PlacementJobState.copied, PlacementJobState.verified,
                    PlacementJobState.evicting,
                }
                and job.copy_receipt is not None
                and str(job.destination_root.resolve(strict=False)) == destination_root
            ):
                managed[Path(job.relative_destination).as_posix()] = job.copy_receipt.sha256
        rows = db.execute(
            "SELECT j.payload FROM media_optimization_jobs j "
            "JOIN media_optimization_reservations r ON r.job_id=j.job_id "
            "WHERE r.destination_root=? AND r.state='committed'",
            (destination_root,),
        ).fetchall()
        for (payload,) in rows:
            try:
                job = OptimizationJob.from_dict(json.loads(payload))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored optimization job is malformed during capacity inventory.") from exc
            if job.candidate_sha256 and str(job.destination_root.resolve(strict=False)) == destination_root:
                managed[Path(job.relative_destination).as_posix()] = job.candidate_sha256
        return managed

    def placement_capacity_usage(self, destination_root: str | Path) -> dict[str, int] | None:
        """Report configured budget, active reservations, and remaining bytes."""
        try:
            canonical_root = str(Path(destination_root).resolve(strict=True))
        except OSError as exc:
            raise ValueError("Placement capacity root must be an existing directory.") from exc
        with closing(self._connect()) as db:
            capacity = db.execute(
                "SELECT capacity_bytes,minimum_free_bytes FROM media_placement_capacity "
                "WHERE destination_root=?", (canonical_root,),
            ).fetchone()
            if capacity is None:
                return None
            usage = db.execute("""
                SELECT
                    (SELECT COALESCE(SUM(reserved_bytes),0) FROM media_placement_reservations
                     WHERE destination_root=?) +
                    (SELECT COALESCE(SUM(reserved_bytes),0) FROM media_optimization_reservations
                     WHERE destination_root=?),
                    (SELECT COALESCE(SUM(reserved_bytes),0) FROM media_placement_reservations
                     WHERE destination_root=? AND state='committed') +
                    (SELECT COALESCE(SUM(reserved_bytes),0) FROM media_optimization_reservations
                     WHERE destination_root=? AND state='committed')
            """, (canonical_root, canonical_root, canonical_root, canonical_root)).fetchone()
            inventory = db.execute(
                "SELECT unmanaged_bytes,file_count FROM media_placement_inventory WHERE destination_root=?",
                (canonical_root,),
            ).fetchone()
        usable = int(capacity[0]) - int(capacity[1])
        unmanaged_bytes = int(inventory[0]) if inventory is not None else 0
        reserved = int(usage[0]) + unmanaged_bytes
        return {
            "capacity_bytes": int(capacity[0]),
            "minimum_free_bytes": int(capacity[1]),
            "usable_bytes": usable,
            "reserved_bytes": reserved,
            "committed_bytes": int(usage[1]),
            "available_bytes": usable - reserved,
            "observed_unmanaged_bytes": unmanaged_bytes,
            "observed_file_count": int(inventory[1]) if inventory is not None else 0,
        }

    @staticmethod
    def _ensure_optimization_reservation(
        db: sqlite3.Connection, job: OptimizationJob, *, now: datetime,
    ) -> None:
        try:
            canonical_root = str(job.destination_root.resolve(strict=True))
        except OSError as exc:
            raise CatalogError("Optimization destination root is unavailable.") from exc
        capacity = db.execute(
            "SELECT capacity_bytes,minimum_free_bytes FROM media_placement_capacity "
            "WHERE destination_root=?", (canonical_root,),
        ).fetchone()
        if capacity is None:
            raise CatalogError("Optimization requires configured destination capacity.")
        existing = db.execute(
            "SELECT destination_root,reserved_bytes FROM media_optimization_reservations WHERE job_id=?",
            (job.job_id,),
        ).fetchone()
        if existing is not None:
            if existing[0] != canonical_root or existing[1] != job.max_output_bytes:
                raise CatalogError("Optimization capacity reservation conflicts with the job.")
            return
        usage = db.execute(
            "SELECT (SELECT COALESCE(SUM(reserved_bytes),0) FROM media_placement_reservations "
            "WHERE destination_root=?) + (SELECT COALESCE(SUM(reserved_bytes),0) "
            "FROM media_optimization_reservations WHERE destination_root=?) + "
            "COALESCE((SELECT unmanaged_bytes FROM media_placement_inventory WHERE destination_root=?),0)",
            (canonical_root, canonical_root, canonical_root),
        ).fetchone()
        usable_bytes = int(capacity[0]) - int(capacity[1])
        if int(usage[0]) + job.max_output_bytes > usable_bytes:
            raise CatalogError("Optimization exceeds the configured destination capacity.")
        db.execute("""
            INSERT INTO media_optimization_reservations
                (job_id,destination_root,reserved_bytes,state,created_at)
            VALUES (?,?,?,'reserved',?)
        """, (
            job.job_id, canonical_root, job.max_output_bytes,
            now.astimezone(timezone.utc).isoformat(),
        ))

    @staticmethod
    def _ensure_placement_reservation(
        db: sqlite3.Connection, job: PlacementJob, *, now: datetime,
    ) -> None:
        try:
            canonical_root = str(job.destination_root.resolve(strict=True))
        except OSError as exc:
            raise CatalogError("Placement destination root is unavailable.") from exc
        capacity = db.execute(
            "SELECT capacity_bytes,minimum_free_bytes FROM media_placement_capacity "
            "WHERE destination_root=?", (canonical_root,),
        ).fetchone()
        if capacity is None:
            return
        existing = db.execute(
            "SELECT destination_root,reserved_bytes FROM media_placement_reservations WHERE job_id=?",
            (job.job_id,),
        ).fetchone()
        if existing is not None:
            if existing[0] != canonical_root:
                raise CatalogError("Placement capacity reservation conflicts with the job.")
            if existing[1] == 0 and job.state == PlacementJobState.planned:
                usage = db.execute(
                    "SELECT (SELECT COALESCE(SUM(reserved_bytes),0) FROM media_placement_reservations "
                    "WHERE destination_root=?) + (SELECT COALESCE(SUM(reserved_bytes),0) "
                    "FROM media_optimization_reservations WHERE destination_root=?) + "
                    "COALESCE((SELECT unmanaged_bytes FROM media_placement_inventory WHERE destination_root=?),0)",
                    (canonical_root, canonical_root, canonical_root),
                ).fetchone()
                usable_bytes = int(capacity[0]) - int(capacity[1])
                if int(usage[0]) + job.expected_size_bytes > usable_bytes:
                    raise CatalogError("Placement exceeds the configured destination capacity.")
                db.execute(
                    "UPDATE media_placement_reservations SET reserved_bytes=?,state='reserved',created_at=? "
                    "WHERE job_id=?",
                    (job.expected_size_bytes, now.astimezone(timezone.utc).isoformat(), job.job_id),
                )
                return
            if existing[1] != job.expected_size_bytes:
                raise CatalogError("Placement capacity reservation conflicts with the job.")
            return
        usage = db.execute(
            "SELECT (SELECT COALESCE(SUM(reserved_bytes),0) FROM media_placement_reservations "
            "WHERE destination_root=?) + (SELECT COALESCE(SUM(reserved_bytes),0) "
            "FROM media_optimization_reservations WHERE destination_root=?) + "
            "COALESCE((SELECT unmanaged_bytes FROM media_placement_inventory WHERE destination_root=?),0)",
            (canonical_root, canonical_root, canonical_root),
        ).fetchone()
        usable_bytes = int(capacity[0]) - int(capacity[1])
        if int(usage[0]) + job.expected_size_bytes > usable_bytes:
            raise CatalogError("Placement exceeds the configured destination capacity.")
        state = (
            "committed" if job.state in {PlacementJobState.copied, PlacementJobState.verified}
            else "reserved"
        )
        db.execute("""
            INSERT INTO media_placement_reservations
                (job_id,destination_root,reserved_bytes,state,created_at)
            VALUES (?,?,?,?,?)
        """, (
            job.job_id, canonical_root, job.expected_size_bytes, state,
            now.astimezone(timezone.utc).isoformat(),
        ))

    @staticmethod
    def _validate_placement_source_offer(
        db: sqlite3.Connection, job: PlacementJob, *, at: datetime,
    ) -> None:
        """Bind a durable copy to fresh source readback and its live scoped grant."""
        if job.source_grant_id is None:
            raise PlacementAuthorizationError("Durable placement requires an explicit source playback grant.")
        if at.tzinfo is None or at.utcoffset() is None:
            raise ValueError("Placement source authorization time must include a timezone.")
        row = db.execute("""
            SELECT o.payload,g.permissions,g.valid_from,g.valid_until,g.revoked_at
            FROM media_delivery_offers o
            JOIN media_offer_grants g
              ON g.principal_scope=o.principal_scope AND g.offer_id=o.offer_id
            WHERE o.principal_scope=? AND o.offer_id=? AND g.grant_id=?
        """, (job.principal_scope, job.source_offer_id, job.source_grant_id)).fetchone()
        if row is None:
            raise PlacementAuthorizationError("Placement source offer or viewer grant is unavailable.")
        try:
            offer = DeliveryOffer.from_dict(json.loads(row[0]))
            grant = OfferGrant(
                grant_id=job.source_grant_id, offer_id=job.source_offer_id,
                principal_scope=job.principal_scope,
                permissions=frozenset(json.loads(row[1])),
                valid_from=datetime.fromisoformat(row[2]) if row[2] else None,
                valid_until=datetime.fromisoformat(row[3]) if row[3] else None,
                revoked_at=datetime.fromisoformat(row[4]) if row[4] else None,
            )
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored placement source offer or grant is malformed.") from exc
        evidence = offer.verified_readiness_evidence
        now = at.astimezone(timezone.utc)
        freshness_cutoff = now - timedelta(minutes=5)
        try:
            source_path_hash = hashlib.sha256(str(job.source_path.resolve(strict=True)).encode()).hexdigest()
        except OSError as exc:
            raise CatalogError("Authorized placement source file is unavailable.") from exc
        if (
            offer.readiness != OfferReadiness.ready
            or offer.provider != "jellyfin"
            or offer.work_id != job.work_id
            or offer.source_revision != job.source_revision
            or offer.principal_scope != job.principal_scope
            or offer.observed_at.astimezone(timezone.utc) < freshness_cutoff
            or evidence is None
            or evidence.kind != OfferEvidenceKind.destination_readback
            or evidence.observed_at.astimezone(timezone.utc) < freshness_cutoff
            or evidence.source_revision != job.source_revision
            or evidence.provider_item_id != offer.provider_item_id
            or evidence.video_codec != offer.video_codec.casefold()
            or evidence.width != offer.width or evidence.height != offer.height
            or evidence.content_sha256 != job.expected_sha256
            or evidence.destination_path_sha256 != source_path_hash
            or not grant.allows_playback(offer, job.principal_scope, now)
        ):
            raise PlacementAuthorizationError("Placement source is stale, unauthorized, or does not match the selected offer.")

    def begin_placement_eviction(
        self, job_id: str, *, at: datetime | None = None,
    ) -> PlacementJob:
        """Withdraw cache eligibility before unlinking its verified bytes."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Placement eviction time must include a timezone.")
        now_utc = now.astimezone(timezone.utc)
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
            if row is None:
                raise CatalogError("Placement job is unavailable.")
            try:
                job = PlacementJob.from_dict(json.loads(row[0]))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored placement job is malformed.") from exc
            if job.state == PlacementJobState.evicting:
                return job
            if job.state != PlacementJobState.verified or job.copy_receipt is None:
                raise CatalogError("Only a verified placement can be evicted.")
            active_session = db.execute(
                "SELECT 1 FROM media_hls_sessions WHERE principal_scope=? AND offer_id=? "
                "AND expires_at>? LIMIT 1",
                (job.principal_scope, f"placement:{job.job_id}", now_utc.isoformat()),
            ).fetchone()
            if active_session is not None:
                raise CatalogError("Placement has an active HLS playback session.")
            evicting = replace(
                job, state=PlacementJobState.evicting,
                updated_at=now_utc,
            )
            self._save_placement_job(db, evicting)
            return evicting

    def complete_placement_eviction(
        self, job_id: str, *, at: datetime | None = None,
    ) -> PlacementJob:
        """Record verified unlink, revoke derived grants, and release capacity."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Placement eviction time must include a timezone.")
        now_utc = now.astimezone(timezone.utc)
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
            if row is None:
                raise CatalogError("Placement job is unavailable.")
            try:
                job = PlacementJob.from_dict(json.loads(row[0]))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored placement job is malformed.") from exc
            if job.state == PlacementJobState.evicted:
                return job
            if job.state != PlacementJobState.evicting:
                raise CatalogError("Placement eviction was not started.")
            offer_id = f"placement:{job.job_id}"
            db.execute(
                "UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? "
                "AND offer_id=? AND revoked_at IS NULL",
                (now_utc.isoformat(), job.principal_scope, offer_id),
            )
            if job.readback_evidence is not None:
                db.execute(
                    "UPDATE provider_media_items SET freshness='stale' WHERE provider='jellyfin' "
                    "AND principal_scope=? AND provider_item_id=?",
                    (job.principal_scope, job.readback_evidence.provider_item_id),
                )
            db.execute(
                "UPDATE media_placement_reservations SET reserved_bytes=0 WHERE job_id=?",
                (job.job_id,),
            )
            evicted = replace(
                job, state=PlacementJobState.evicted, updated_at=now_utc,
            )
            self._save_placement_job(db, evicted)
            db.execute(
                "INSERT INTO media_scope_revisions(principal_scope,revision) VALUES (?,1) "
                "ON CONFLICT(principal_scope) DO UPDATE SET revision=media_scope_revisions.revision+1",
                (job.principal_scope,),
            )
            return evicted

    def list_evicting_placement_jobs(self, *, limit: int = 100) -> list[PlacementJob]:
        """Return a bounded page of copies withdrawn while physical unlink recovers."""
        if not 1 <= limit <= 1000:
            raise ValueError("Placement eviction batch must contain 1 to 1000 jobs.")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE state='evicting' "
                "ORDER BY updated_at,job_id LIMIT ?", (limit,),
            ).fetchall()
        try:
            return [PlacementJob.from_dict(json.loads(row[0])) for row in rows]
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored evicting placement job is malformed.") from exc

    def get_placement_job(self, job_id: str) -> PlacementJob | None:
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
        if row is None:
            return None
        try:
            return PlacementJob.from_dict(json.loads(row[0]))
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored placement job is malformed.") from exc

    def list_placement_jobs(
        self, principal_scope: str, *, limit: int = 100, offset: int = 0,
    ) -> tuple[PlacementJob, ...]:
        """List durable copy jobs from exactly one viewer scope."""
        if not principal_scope.strip():
            return ()
        if not 1 <= limit <= 100 or not 0 <= offset <= 1_000_000:
            raise ValueError("Placement job page limits are invalid.")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE principal_scope=? "
                "ORDER BY updated_at DESC,job_id LIMIT ? OFFSET ?",
                (principal_scope, limit, offset),
            ).fetchall()
        try:
            jobs = tuple(PlacementJob.from_dict(json.loads(row[0])) for row in rows)
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored placement job is malformed.") from exc
        if any(job.principal_scope != principal_scope for job in jobs):
            raise CatalogError("Stored placement job scope is inconsistent.")
        return jobs

    def cancel_planned_placement_job(
        self, job_id: str, *, reason: str = "cancelled by operator",
        at: datetime | None = None,
    ) -> PlacementJob:
        """Abandon unstarted or cleanly failed work and release its reservation.

        A destination that already contains bytes is never treated as an empty
        reservation. A failed attempt is released only when both its
        deterministic destination and staging artifacts are absent.
        """
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Placement job time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
            if row is None:
                raise CatalogError("Placement job is unavailable.")
            try:
                job = PlacementJob.from_dict(json.loads(row[0]))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored placement job is malformed.") from exc
            if job.state == PlacementJobState.cancelled:
                return job
            safe_to_abandon = (
                job.state == PlacementJobState.planned and job.attempts == 0
            ) or job.state == PlacementJobState.failed
            if (
                not safe_to_abandon or job.copy_receipt is not None
                or job.readback_evidence is not None
            ):
                raise CatalogError("Only unstarted or failed placement work can be cancelled.")
            try:
                root_info = job.destination_root.lstat()
                if not stat.S_ISDIR(root_info.st_mode):
                    raise CatalogError("Placement destination root is unsafe; reservation cannot be released.")
                destination_root = job.destination_root.resolve(strict=True)
            except OSError as exc:
                raise CatalogError("Placement destination root is unavailable; reservation cannot be released.") from exc
            try:
                stage_info = job.staging_root.lstat()
            except FileNotFoundError:
                stage_info = None
            except OSError as exc:
                raise CatalogError("Placement staging root cannot be checked before cancellation.") from exc
            if stage_info is not None and not stat.S_ISDIR(stage_info.st_mode):
                raise CatalogError("Placement staging root is unsafe; reservation cannot be released.")
            destination = destination_root.joinpath(*job.relative_destination.split("/"))
            if destination.exists() or destination.is_symlink():
                raise CatalogError("Placement destination has bytes or a conflicting entry; reservation cannot be released.")
            parent = destination.parent
            while parent != destination_root and destination_root in parent.parents:
                if parent.is_symlink() or (parent.exists() and not parent.is_dir()):
                    raise CatalogError("Placement destination path is unsafe; reservation cannot be released.")
                parent = parent.parent
            if stage_info is not None:
                stage_root = job.staging_root.resolve(strict=True)
                stage_key = hashlib.sha256(f"{job.job_id}\0{destination}".encode()).hexdigest()[:32]
                for suffix in ("staged", "part"):
                    artifact = stage_root / f".{stage_key}.{suffix}"
                    if artifact.exists() or artifact.is_symlink():
                        raise CatalogError("Placement staging artifact exists; reservation cannot be released.")
            cancelled = replace(
                job, state=PlacementJobState.cancelled,
                error=(reason.strip() or "cancelled by operator")[:500],
                updated_at=now.astimezone(timezone.utc),
            )
            self._save_placement_job(db, cancelled)
            db.execute("DELETE FROM media_placement_reservations WHERE job_id=?", (job_id,))
            return cancelled

    def list_stale_placement_jobs(
        self, *, before: datetime, limit: int = 100,
    ) -> list[PlacementJob]:
        """Return old in-flight copies for an external recovery worker."""
        if before.tzinfo is None or before.utcoffset() is None:
            raise ValueError("Placement recovery cutoff must include a timezone.")
        if not 1 <= limit <= 1000:
            raise ValueError("Placement recovery batch must contain 1 to 1000 jobs.")
        cutoff = before.astimezone(timezone.utc).isoformat()
        with closing(self._connect()) as db:
            rows = db.execute("""
                SELECT payload FROM media_placement_jobs
                WHERE state='copying' AND updated_at<=?
                ORDER BY updated_at,job_id LIMIT ?
            """, (cutoff, limit)).fetchall()
        try:
            return [PlacementJob.from_dict(json.loads(row[0])) for row in rows]
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored placement job is malformed.") from exc

    def list_planned_placement_jobs(self, *, limit: int = 100) -> list[PlacementJob]:
        """Return planned copies for a bounded execution worker batch."""
        if not 1 <= limit <= 1000:
            raise ValueError("Placement execution batch must contain 1 to 1000 jobs.")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE state='planned' "
                "ORDER BY updated_at,job_id LIMIT ?", (limit,),
            ).fetchall()
        try:
            return [PlacementJob.from_dict(json.loads(row[0])) for row in rows]
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored placement job is malformed.") from exc

    def mark_placement_copying(
        self, job_id: str, *, at: datetime | None = None,
    ) -> PlacementJob:
        """Mark or resume a copy attempt; filesystem publication is idempotent."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Placement job time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
            if row is None:
                raise CatalogError("Placement job is unavailable.")
            try:
                job = PlacementJob.from_dict(json.loads(row[0]))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored placement job is malformed.") from exc
            if job.state in {
                PlacementJobState.verified, PlacementJobState.evicting,
                PlacementJobState.evicted, PlacementJobState.cancelled,
            }:
                raise CatalogError("Verified, evicting, evicted, or cancelled placement jobs cannot return to copying.")
            self._validate_placement_source_offer(db, job, at=now)
            self._ensure_placement_reservation(db, job, now=now)
            resumed = replace(
                job, state=PlacementJobState.copying, attempts=job.attempts + 1,
                copy_receipt=None, readback_evidence=None, error=None,
                updated_at=now.astimezone(timezone.utc),
            )
            self._save_placement_job(db, resumed)
            return resumed

    def mark_placement_copied(
        self, job_id: str, receipt: PlacementCopyReceipt, *, at: datetime | None = None,
    ) -> PlacementJob:
        """Persist a verified copy receipt without implying destination indexing."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Placement job time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
            if row is None:
                raise CatalogError("Placement job is unavailable.")
            try:
                job = PlacementJob.from_dict(json.loads(row[0]))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored placement job is malformed.") from exc
            destination = (job.destination_root / job.relative_destination).resolve()
            if (
                job.state not in {
                    PlacementJobState.copying, PlacementJobState.failed, PlacementJobState.copied,
                }
                or receipt.job_id != job.job_id
                or receipt.source_revision != job.source_revision
                or receipt.sha256.casefold() != job.expected_sha256.casefold()
                or receipt.size_bytes != job.expected_size_bytes
                or receipt.destination_path.resolve() != destination
            ):
                raise CatalogError("Placement receipt does not match the persisted job.")
            reservation = db.execute(
                "SELECT destination_root,reserved_bytes FROM media_placement_reservations WHERE job_id=?",
                (job.job_id,),
            ).fetchone()
            canonical_root = str(job.destination_root.resolve(strict=True))
            capacity = db.execute(
                "SELECT 1 FROM media_placement_capacity WHERE destination_root=?",
                (canonical_root,),
            ).fetchone()
            if capacity is not None and (
                reservation is None or reservation[0] != canonical_root
                or reservation[1] != receipt.size_bytes
            ):
                raise CatalogError("Placement copy has no matching capacity reservation.")
            if reservation is not None:
                db.execute(
                    "UPDATE media_placement_reservations SET state='committed' WHERE job_id=?",
                    (job.job_id,),
                )
            copied = replace(
                job, state=PlacementJobState.copied, copy_receipt=receipt,
                error=None, updated_at=now.astimezone(timezone.utc),
            )
            self._save_placement_job(db, copied)
            return copied

    def complete_placement_offer(
        self,
        job_id: str,
        evidence: OfferEvidence,
        offer: DeliveryOffer,
        grant: OfferGrant,
        catalog_item: ProviderMediaItem,
        *,
        at: datetime | None = None,
    ) -> PlacementJob:
        """Atomically bind readback, verified job, ready offer, and scoped grant."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Placement verification time must include a timezone.")
        catalog_identity = project_media_identity(
            catalog_item.provider, catalog_item.provider_item_id,
            catalog_item.media_type, catalog_item.provider_ids,
        )
        if (
            evidence.kind != OfferEvidenceKind.destination_readback
            or offer.readiness != OfferReadiness.ready
            or offer.verified_readiness_evidence != evidence
            or grant.offer_id != offer.offer_id
            or grant.principal_scope != offer.principal_scope
            or "playback.read" not in grant.permissions
            or not grant.allows_playback(offer, offer.principal_scope, now)
            or offer.provider != "jellyfin"
            or catalog_item.provider != offer.provider
            or catalog_item.provider_item_id != offer.provider_item_id
            or catalog_item.principal_scope != offer.principal_scope
            or catalog_item.source_revision != offer.source_revision
            or catalog_item.media_type not in {"movie", "episode"}
            or catalog_item.raw_reference.get("Id") != offer.provider_item_id
            or catalog_identity is None or catalog_identity["work_id"] != offer.work_id
            or not evidence.reference.startswith(f"jellyfin:{offer.provider_item_id}:")
            or evidence.provider_item_id != offer.provider_item_id
            or evidence.video_codec != offer.video_codec.casefold()
            or evidence.width != offer.width or evidence.height != offer.height
        ):
            raise CatalogError("Ready offer, readback, and viewer grant do not agree.")
        payload = json.dumps(offer.to_dict(), sort_keys=True, separators=(",", ":"))
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
            if row is None:
                raise CatalogError("Placement job is unavailable.")
            try:
                job = PlacementJob.from_dict(json.loads(row[0]))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored placement job is malformed.") from exc
            try:
                receipt_path_sha256 = hashlib.sha256(
                    str(job.copy_receipt.destination_path.resolve(strict=True)).encode()
                ).hexdigest() if job.copy_receipt is not None else None
            except OSError as exc:
                raise CatalogError("Copied placement is unavailable for readback publication.") from exc
            if (
                job.state not in {PlacementJobState.copied, PlacementJobState.verified}
                or job.copy_receipt is None
                or evidence.source_revision != job.source_revision
                or offer.source_revision != job.source_revision
                or offer.work_id != job.work_id
                or offer.principal_scope != job.principal_scope
                or evidence.content_sha256 != job.copy_receipt.sha256
                or evidence.destination_path_sha256 != receipt_path_sha256
            ):
                raise CatalogError("Destination readback does not match the copied placement job.")
            if job.state == PlacementJobState.verified:
                existing_offer = db.execute(
                    "SELECT payload FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?",
                    (offer.principal_scope, offer.offer_id),
                ).fetchone()
                existing_grant = db.execute(
                    "SELECT permissions,valid_from,valid_until,revoked_at FROM media_offer_grants "
                    "WHERE principal_scope=? AND grant_id=? AND offer_id=?",
                    (grant.principal_scope, grant.grant_id, grant.offer_id),
                ).fetchone()
                same_grant = existing_grant is not None and tuple(existing_grant) == (
                    json.dumps(sorted(grant.permissions)),
                    grant.valid_from.astimezone(timezone.utc).isoformat() if grant.valid_from else None,
                    grant.valid_until.astimezone(timezone.utc).isoformat() if grant.valid_until else None,
                    grant.revoked_at.astimezone(timezone.utc).isoformat() if grant.revoked_at else None,
                )
                if (
                    job.readback_evidence == evidence and existing_offer is not None
                    and existing_offer[0] == payload and same_grant
                ):
                    return job
                raise CatalogError("Verified placement conflicts with a different ready offer.")

            stored = db.execute(
                "SELECT observed_at FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?",
                (offer.principal_scope, offer.offer_id),
            ).fetchone()
            if stored is not None and stored[0] > offer.observed_at.astimezone(timezone.utc).isoformat():
                raise CatalogError("Destination offer readback is older than the stored offer.")
            db.execute("""
                INSERT INTO media_delivery_offers
                    (principal_scope,offer_id,work_id,observed_at,payload)
                VALUES (?,?,?,?,?)
                ON CONFLICT(principal_scope,offer_id) DO UPDATE SET
                    work_id=excluded.work_id,observed_at=excluded.observed_at,payload=excluded.payload
            """, (
                offer.principal_scope, offer.offer_id, offer.work_id,
                offer.observed_at.astimezone(timezone.utc).isoformat(), payload,
            ))
            try:
                db.execute("""
                    INSERT INTO media_offer_grants
                        (principal_scope,grant_id,offer_id,permissions,valid_from,valid_until,revoked_at)
                    VALUES (?,?,?,?,?,?,?)
                """, (
                    grant.principal_scope, grant.grant_id, grant.offer_id,
                    json.dumps(sorted(grant.permissions)),
                    grant.valid_from.astimezone(timezone.utc).isoformat() if grant.valid_from else None,
                    grant.valid_until.astimezone(timezone.utc).isoformat() if grant.valid_until else None,
                    grant.revoked_at.astimezone(timezone.utc).isoformat() if grant.revoked_at else None,
                ))
            except sqlite3.IntegrityError as exc:
                raise CatalogError("Placement offer grant identity is already in use.") from exc
            db.execute("""
                INSERT INTO provider_media_items (
                    provider,principal_scope,provider_item_id,title,title_key,media_type,release_year,
                    provider_ids,raw_reference,source_revision,observed_at,freshness
                ) VALUES (?,?,?,?,?,?,?,?,?,?,?,'fresh')
                ON CONFLICT(provider,principal_scope,provider_item_id) DO UPDATE SET
                    title=excluded.title,title_key=excluded.title_key,media_type=excluded.media_type,
                    release_year=excluded.release_year,provider_ids=excluded.provider_ids,
                    raw_reference=excluded.raw_reference,source_revision=excluded.source_revision,
                    observed_at=excluded.observed_at,freshness='fresh'
            """, (
                catalog_item.provider, catalog_item.principal_scope, catalog_item.provider_item_id,
                catalog_item.title, _title_key(catalog_item.title), catalog_item.media_type,
                catalog_item.release_year,
                json.dumps(catalog_item.provider_ids or {}, sort_keys=True),
                json.dumps(catalog_item.raw_reference, sort_keys=True), catalog_item.source_revision,
                catalog_item.observed_at,
            ))
            db.execute(
                "INSERT INTO media_scope_revisions(principal_scope,revision) VALUES (?,1) "
                "ON CONFLICT(principal_scope) DO UPDATE SET revision=media_scope_revisions.revision+1",
                (catalog_item.principal_scope,),
            )
            completed = replace(
                job, state=PlacementJobState.verified, readback_evidence=evidence,
                error=None, updated_at=now.astimezone(timezone.utc),
            )
            self._save_placement_job(db, completed)
            return completed

    def mark_placement_failed(
        self, job_id: str, error: str, *, at: datetime | None = None,
    ) -> PlacementJob:
        """Record retryable failure without overwriting a concurrent success."""
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Placement job time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            row = db.execute(
                "SELECT payload FROM media_placement_jobs WHERE job_id=?", (job_id,),
            ).fetchone()
            if row is None:
                raise CatalogError("Placement job is unavailable.")
            try:
                job = PlacementJob.from_dict(json.loads(row[0]))
            except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
                raise CatalogError("Stored placement job is malformed.") from exc
            if job.state not in {
                PlacementJobState.copied, PlacementJobState.verified,
                PlacementJobState.evicting, PlacementJobState.evicted,
                PlacementJobState.cancelled,
            }:
                job = replace(
                    job, state=PlacementJobState.failed, copy_receipt=None,
                    readback_evidence=None, error=error[:500],
                    updated_at=now.astimezone(timezone.utc),
                )
                self._save_placement_job(db, job)
            return job

    @staticmethod
    def _save_placement_job(db: sqlite3.Connection, job: PlacementJob) -> None:
        db.execute("""
            UPDATE media_placement_jobs
            SET state=?,updated_at=?,payload=? WHERE job_id=?
        """, (
            job.state.value,
            (job.updated_at or datetime.now(timezone.utc)).astimezone(timezone.utc).isoformat(),
            json.dumps(job.to_dict(), sort_keys=True, separators=(",", ":")),
            job.job_id,
        ))

    def search(
        self, principal_scope: str, query: str, *, provider: str | None = None,
        include_stale: bool = True, limit: int = 100,
    ) -> list[dict[str, Any]]:
        """Search one already-authorized principal projection; never merge matches."""
        if not 1 <= limit <= 1000:
            raise ValueError("Catalog search limit must be between 1 and 1000.")
        return list(self.search_page(
            principal_scope, query, provider=provider, include_stale=include_stale,
            limit=limit, mode="substring",
        ).items)

    def search_page(
        self,
        principal_scope: str,
        query: str,
        *,
        provider: str | None = None,
        include_stale: bool = False,
        limit: int = 100,
        mode: str = "substring",
        cursor: str | None = None,
    ) -> CatalogPage:
        """Return one bounded keyset page bound to filters and a catalog snapshot.

        A sync or freshness-state change invalidates outstanding cursors. This
        keeps pagination deterministic without retaining old catalog versions.
        """
        if not principal_scope.strip() or not query.strip():
            return CatalogPage((), None, 0)
        if not 1 <= limit <= 1000:
            raise ValueError("Catalog page size must be between 1 and 1000.")
        if mode not in {"prefix", "substring"}:
            raise ValueError("Catalog search mode must be 'prefix' or 'substring'.")
        query_key = _title_key(query)
        scope_key = principal_scope
        provider_key = provider
        secret = self._cursor_secret()
        expected = {
            "v": 1,
            "scope": scope_key,
            "query": query_key,
            "provider": provider_key,
            "include_stale": bool(include_stale),
            "mode": mode,
            "limit": limit,
        }
        after: tuple[str, str, str] | None = None
        expected_revision: int | None = None
        if cursor is not None:
            payload = self._decode_cursor(cursor, secret)
            for key, value in expected.items():
                if payload.get(key) != value:
                    raise InvalidCatalogCursor("Catalog cursor does not match the requested scope or filters.")
            revision = payload.get("revision")
            position = payload.get("after")
            if not isinstance(revision, int) or not isinstance(position, list) or len(position) != 3 \
                    or not all(isinstance(value, str) for value in position):
                raise InvalidCatalogCursor("Catalog cursor is malformed.")
            expected_revision = revision
            after = (position[0], position[1], position[2])

        with closing(self._connect()) as db:
            db.execute("BEGIN")
            row = db.execute(
                "SELECT revision FROM media_scope_revisions WHERE principal_scope=?", (scope_key,),
            ).fetchone()
            revision = int(row[0]) if row else 0
            if expected_revision is not None and expected_revision != revision:
                raise StaleCatalogCursor("Catalog changed after this cursor's snapshot.")
            clauses = ["principal_scope=?", "title_key LIKE ? ESCAPE '\\'"]
            needle = _escape_like(query_key)
            pattern = needle + "%" if mode == "prefix" else "%" + needle + "%"
            params: list[Any] = [scope_key, pattern]
            if provider_key is not None:
                clauses.append("provider=?")
                params.append(provider_key)
            if not include_stale:
                clauses.append("freshness='fresh'")
            if after is not None:
                clauses.append("(title_key COLLATE NOCASE > ? OR "
                               "(title_key COLLATE NOCASE = ? AND "
                               "(provider > ? OR (provider = ? AND provider_item_id > ?))))")
                params.extend((after[0], after[0], after[1], after[1], after[2]))
            if mode == "substring":
                remaining = SUBSTRING_SEARCH_VM_BUDGET

                def enforce_substring_budget() -> int:
                    nonlocal remaining
                    remaining -= 1_000
                    return int(remaining < 0)

                db.set_progress_handler(enforce_substring_budget, 1_000)
            try:
                rows = db.execute(
                    "SELECT provider,provider_item_id,principal_scope,title,title_key,media_type,release_year,"
                    "provider_ids,raw_reference,source_revision,observed_at,freshness,metadata_overrides,"
                    "identity_review_namespace,identity_review_value,identity_review_source_revision,"
                    "identity_reviewed_by,identity_reviewed_at "
                    "FROM provider_media_items WHERE " + " AND ".join(clauses)
                    + " ORDER BY title_key COLLATE NOCASE,provider,provider_item_id LIMIT ?",
                    [*params, limit + 1],
                ).fetchall()
            except sqlite3.OperationalError as exc:
                if mode == "substring" and "interrupted" in str(exc).casefold():
                    raise CatalogSearchTooBroad(
                        "Substring search exceeded its bounded work budget; use a more specific query."
                    ) from exc
                raise
            finally:
                if mode == "substring":
                    db.set_progress_handler(None, 0)
        has_more = len(rows) > limit
        page_rows = rows[:limit]
        next_cursor = None
        if has_more and page_rows:
            last = page_rows[-1]
            payload = {
                **expected,
                "revision": revision,
                "after": [last[4], last[0], last[1]],
            }
            next_cursor = self._encode_cursor(payload, secret)
        return CatalogPage(tuple(self._row_to_item(row) for row in page_rows), next_cursor, revision)

    def browse_page(
        self,
        principal_scope: str,
        *,
        provider: str | None = None,
        media_type: str | None = None,
        include_stale: bool = False,
        limit: int = 100,
        cursor: str | None = None,
    ) -> CatalogPage:
        """Return a bounded, cursor-stable listing of one scoped catalog."""
        if not principal_scope.strip():
            return CatalogPage((), None, 0)
        if not 1 <= limit <= 1000:
            raise ValueError("Catalog page size must be between 1 and 1000.")
        if provider is not None and not provider.strip():
            raise ValueError("Catalog provider filter cannot be empty.")
        if media_type is not None and not media_type.strip():
            raise ValueError("Catalog media type filter cannot be empty.")
        expected = {
            "v": 1, "scope": principal_scope, "query": "", "provider": provider,
            "media_type": media_type, "include_stale": bool(include_stale),
            "mode": "browse", "limit": limit,
        }
        secret = self._cursor_secret()
        after: tuple[str, str, str] | None = None
        expected_revision: int | None = None
        if cursor is not None:
            payload = self._decode_cursor(cursor, secret)
            for key, value in expected.items():
                if payload.get(key) != value:
                    raise InvalidCatalogCursor("Catalog cursor does not match the requested scope or filters.")
            position = payload.get("after")
            revision = payload.get("revision")
            if (
                not isinstance(revision, int) or not isinstance(position, list) or len(position) != 3
                or not all(isinstance(value, str) for value in position)
            ):
                raise InvalidCatalogCursor("Catalog cursor is malformed.")
            expected_revision = revision
            after = (position[0], position[1], position[2])

        with closing(self._connect()) as db:
            db.execute("BEGIN")
            row = db.execute(
                "SELECT revision FROM media_scope_revisions WHERE principal_scope=?", (principal_scope,),
            ).fetchone()
            revision = int(row[0]) if row else 0
            if expected_revision is not None and expected_revision != revision:
                raise StaleCatalogCursor("Catalog changed after this cursor's snapshot.")
            clauses = ["principal_scope=?"]
            params: list[Any] = [principal_scope]
            if provider is not None:
                clauses.append("provider=?")
                params.append(provider)
            if media_type is not None:
                clauses.append("media_type=?")
                params.append(media_type)
            if not include_stale:
                clauses.append("freshness='fresh'")
            if after is not None:
                clauses.append("(title_key COLLATE NOCASE > ? OR "
                               "(title_key COLLATE NOCASE = ? AND "
                               "(provider > ? OR (provider = ? AND provider_item_id > ?))))")
                params.extend((after[0], after[0], after[1], after[1], after[2]))
            rows = db.execute(
                "SELECT provider,provider_item_id,principal_scope,title,title_key,media_type,release_year,"
                "provider_ids,raw_reference,source_revision,observed_at,freshness,metadata_overrides,"
                "identity_review_namespace,identity_review_value,identity_review_source_revision,"
                "identity_reviewed_by,identity_reviewed_at "
                "FROM provider_media_items WHERE " + " AND ".join(clauses)
                + " ORDER BY title_key COLLATE NOCASE,provider,provider_item_id LIMIT ?",
                [*params, limit + 1],
            ).fetchall()
        page_rows = rows[:limit]
        next_cursor = None
        if len(rows) > limit and page_rows:
            last = page_rows[-1]
            next_cursor = self._encode_cursor({
                **expected, "revision": revision, "after": [last[4], last[0], last[1]],
            }, secret)
        return CatalogPage(tuple(self._row_to_item(row) for row in page_rows), next_cursor, revision)

    def get_catalog_item(
        self,
        principal_scope: str,
        provider: str,
        provider_item_id: str,
        *,
        include_stale: bool = False,
    ) -> dict[str, Any] | None:
        """Read one exact provider item without crossing its principal scope."""
        if not principal_scope.strip() or not provider.strip() or not provider_item_id.strip():
            return None
        clauses = ["principal_scope=?", "provider=?", "provider_item_id=?"]
        params: list[Any] = [principal_scope, provider, provider_item_id]
        if not include_stale:
            clauses.append("freshness='fresh'")
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT provider,provider_item_id,principal_scope,title,title_key,media_type,release_year,"
                "provider_ids,raw_reference,source_revision,observed_at,freshness,metadata_overrides,"
                "identity_review_namespace,identity_review_value,identity_review_source_revision,"
                "identity_reviewed_by,identity_reviewed_at "
                "FROM provider_media_items WHERE " + " AND ".join(clauses),
                params,
            ).fetchone()
        return self._row_to_item(row) if row else None

    def count_catalog_items(
        self,
        principal_scope: str,
        *,
        provider: str | None = None,
        media_type: str | None = None,
        title_prefix: str | None = None,
    ) -> int:
        """Count fresh catalog rows for a bounded viewer-facing listing."""
        if not isinstance(principal_scope, str) or not principal_scope.strip():
            return 0
        if provider is not None and (not isinstance(provider, str) or not provider.strip()):
            raise ValueError("Catalog provider filter is invalid.")
        if media_type is not None and media_type not in {"movie", "series", "episode"}:
            raise ValueError("Catalog media type filter is invalid.")
        if title_prefix is not None and (
            not isinstance(title_prefix, str) or not title_prefix.strip() or len(title_prefix) > 200
        ):
            raise ValueError("Catalog title prefix is invalid.")
        clauses = ["principal_scope=?", "freshness='fresh'"]
        params: list[Any] = [principal_scope]
        if provider is not None:
            clauses.append("provider=?")
            params.append(provider)
        if media_type is not None:
            clauses.append("media_type=?")
            params.append(media_type)
        if title_prefix is not None:
            clauses.append("title_key LIKE ? ESCAPE '\\'")
            params.append(_escape_like(_title_key(title_prefix)) + "%")
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT COUNT(*) FROM provider_media_items WHERE " + " AND ".join(clauses),
                params,
            ).fetchone()
        return int(row[0])

    def set_manual_metadata_overrides(
        self,
        principal_scope: str,
        provider: str,
        provider_item_id: str,
        overrides: Mapping[str, Any],
        *,
        expected_source_revision: str,
    ) -> dict[str, Any]:
        """Set viewer-scoped local corrections without rewriting provider facts.

        Corrections are stored beside the provider projection and are omitted
        from provider sync upserts, so a rescan preserves them. The exact
        source revision is an optimistic concurrency guard for the editor.
        """
        if (
            not principal_scope.strip() or not provider.strip() or not provider_item_id.strip()
            or not expected_source_revision.strip() or not isinstance(overrides, Mapping)
        ):
            raise ValueError("Manual media metadata identity or revision is invalid.")
        validated = self._validate_manual_metadata_overrides(overrides)
        payload = json.dumps(validated, sort_keys=True, separators=(",", ":"))
        try:
            with closing(self._connect()) as db:
                db.execute("BEGIN IMMEDIATE")
                row = db.execute(
                    "SELECT source_revision,freshness FROM provider_media_items "
                    "WHERE principal_scope=? AND provider=? AND provider_item_id=?",
                    (principal_scope, provider, provider_item_id),
                ).fetchone()
                if row is None or row[1] != CatalogFreshness.fresh.value:
                    raise CatalogError("Manual metadata requires a fresh scoped catalog item.")
                if row[0] != expected_source_revision:
                    raise StaleCatalogCursor("Catalog item changed before the metadata correction was saved.")
                if validated:
                    db.execute(
                        "UPDATE provider_media_items SET metadata_overrides=? "
                        "WHERE principal_scope=? AND provider=? AND provider_item_id=?",
                        (payload, principal_scope, provider, provider_item_id),
                    )
                else:
                    db.execute(
                        "UPDATE provider_media_items SET metadata_overrides='{}' "
                        "WHERE principal_scope=? AND provider=? AND provider_item_id=?",
                        (principal_scope, provider, provider_item_id),
                    )
                db.execute(
                    "INSERT INTO media_scope_revisions(principal_scope,revision) VALUES (?,1) "
                    "ON CONFLICT(principal_scope) DO UPDATE SET revision=revision+1",
                    (principal_scope,),
                )
                db.commit()
        except (sqlite3.Error, OSError) as exc:
            raise CatalogError("Manual media metadata could not be saved safely.") from exc
        item = self.get_catalog_item(principal_scope, provider, provider_item_id)
        if item is None:
            raise CatalogError("Manual metadata item disappeared after save.")
        return item

    def review_catalog_identity(
        self,
        principal_scope: str,
        provider: str,
        provider_item_id: str,
        namespace: str,
        external_id: str,
        *,
        expected_source_revision: str,
        reviewed_by: str,
        at: datetime | None = None,
    ) -> dict[str, Any]:
        """Attach a reviewed external work ID while preserving native edition identity."""
        if (
            provider != "ozma-local" or not principal_scope.strip()
            or not provider_item_id.strip() or not reviewed_by.strip()
            or not expected_source_revision.strip()
        ):
            raise ValueError("Reviewed identity requires a scoped native item and reviewer.")
        if not isinstance(namespace, str) or not isinstance(external_id, str):
            raise ValueError("Reviewed identity namespace and external ID are required.")
        namespace = namespace.casefold()
        external_id = external_id.strip()
        id_patterns = {
            "tmdb": r"[1-9][0-9]{0,11}",
            "tvdb": r"[1-9][0-9]{0,11}",
            "imdb": r"tt[0-9]{7,12}",
        }
        if namespace not in id_patterns or not re.fullmatch(id_patterns[namespace], external_id):
            raise ValueError("Reviewed external ID is malformed or uses an unsupported namespace.")
        now = at or datetime.now(timezone.utc)
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Reviewed identity time must include a timezone.")
        reviewed_at = now.astimezone(timezone.utc).isoformat()
        try:
            with closing(self._connect()) as db:
                db.execute("BEGIN IMMEDIATE")
                row = db.execute(
                    "SELECT media_type,source_revision,freshness,identity_review_namespace,"
                    "identity_review_value,identity_review_source_revision FROM provider_media_items "
                    "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
                    (provider, principal_scope, provider_item_id),
                ).fetchone()
                if row is None or row[2] != CatalogFreshness.fresh.value:
                    raise CatalogError("Reviewed identity requires a fresh native catalog item.")
                if row[1] != expected_source_revision:
                    raise StaleCatalogCursor("Native item changed before its identity review was saved.")
                if namespace not in {"movie": {"tmdb", "imdb"}, "series": {"tvdb", "tmdb"},
                                     "episode": {"tvdb"}}.get(row[0], set()):
                    raise ValueError("External ID namespace is not supported for this media type.")
                identity = project_media_identity(
                    provider, provider_item_id, row[0], None,
                    {"namespace": namespace, "value": external_id},
                )
                if identity is None:
                    raise ValueError("External ID namespace is not supported for this media type.")
                offers_rows = db.execute(
                    "SELECT offer_id,payload FROM media_delivery_offers WHERE principal_scope=? "
                    "AND json_extract(payload,'$.provider')=? "
                    "AND json_extract(payload,'$.provider_item_id')=?",
                    (principal_scope, provider, provider_item_id),
                ).fetchall()
                offer_ids = [offer_row[0] for offer_row in offers_rows]
                if offer_ids:
                    placeholders = ",".join("?" for _ in offer_ids)
                    active_job = db.execute(
                        "SELECT 1 FROM media_placement_jobs WHERE principal_scope=? AND "
                        f"json_extract(payload,'$.source_offer_id') IN ({placeholders}) LIMIT 1",
                        (principal_scope, *offer_ids),
                    ).fetchone()
                    optimization_job = db.execute(
                        "SELECT 1 FROM media_optimization_jobs WHERE principal_scope=? AND "
                        f"json_extract(payload,'$.source_offer_id') IN ({placeholders}) LIMIT 1",
                        (principal_scope, *offer_ids),
                    ).fetchone()
                    if active_job or optimization_job:
                        raise CatalogError(
                            "Identity review is unavailable while a placement or optimization job references this item."
                        )
                db.execute(
                    "UPDATE provider_media_items SET identity_review_namespace=?,identity_review_value=?,"
                    "identity_review_source_revision=?,identity_reviewed_by=?,identity_reviewed_at=? "
                    "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
                    (namespace, external_id, expected_source_revision, reviewed_by, reviewed_at,
                     provider, principal_scope, provider_item_id),
                )
                old_reviewed = (
                    {"namespace": row[3], "value": row[4]}
                    if row[3] and row[4] and row[5] == row[1] else None
                )
                old_identity = project_media_identity(
                    provider, provider_item_id, row[0], None, old_reviewed,
                )
                for offer_id, payload in offers_rows:
                    offer = DeliveryOffer.from_dict(json.loads(payload))
                    updated_offer = replace(offer, work_id=identity["work_id"])
                    updated_payload = json.dumps(
                        updated_offer.to_dict(), sort_keys=True, separators=(",", ":"),
                    )
                    db.execute(
                        "UPDATE media_delivery_offers SET work_id=?,payload=? "
                        "WHERE principal_scope=? AND offer_id=?",
                        (updated_offer.work_id, updated_payload, principal_scope, offer_id),
                    )
                    db.execute(
                        "UPDATE media_hls_sessions SET offer_payload=? WHERE principal_scope=? "
                        "AND offer_id=?",
                        (updated_payload, principal_scope, offer_id),
                    )
                if old_identity and old_identity["work_id"] != identity["work_id"]:
                    progress = db.execute(
                        "SELECT position_ms,duration_ms,watched,updated_at FROM media_playback_progress "
                        "WHERE principal_scope=? AND work_id=? AND edition_id=?",
                        (principal_scope, old_identity["work_id"], identity["edition_id"]),
                    ).fetchone()
                    if progress:
                        db.execute(
                            "INSERT INTO media_playback_progress (principal_scope,work_id,edition_id,"
                            "position_ms,duration_ms,watched,updated_at) VALUES (?,?,?,?,?,?,?) "
                            "ON CONFLICT(principal_scope,work_id,edition_id) DO UPDATE SET "
                            "position_ms=excluded.position_ms,duration_ms=excluded.duration_ms,"
                            "watched=excluded.watched,updated_at=excluded.updated_at "
                            "WHERE excluded.updated_at>media_playback_progress.updated_at",
                            (principal_scope, identity["work_id"], identity["edition_id"], *progress),
                        )
                        db.execute(
                            "DELETE FROM media_playback_progress WHERE principal_scope=? AND work_id=? "
                            "AND edition_id=?",
                            (principal_scope, old_identity["work_id"], identity["edition_id"]),
                        )
                db.execute(
                    "INSERT INTO media_scope_revisions(principal_scope,revision) VALUES (?,1) "
                    "ON CONFLICT(principal_scope) DO UPDATE SET revision=revision+1",
                    (principal_scope,),
                )
                db.commit()
        except (sqlite3.Error, OSError, TypeError, json.JSONDecodeError) as exc:
            raise CatalogError("Reviewed media identity could not be saved safely.") from exc
        item = self.get_catalog_item(principal_scope, provider, provider_item_id)
        if item is None:
            raise CatalogError("Reviewed native item disappeared after its identity update.")
        return item

    @staticmethod
    def _validate_manual_metadata_overrides(overrides: Mapping[str, Any]) -> dict[str, Any]:
        string_fields = {"Overview", "OriginalTitle", "OfficialRating"}
        list_fields = {"Genres", "Tags"}
        number_fields = {"CommunityRating"}
        if set(overrides) - string_fields - list_fields - number_fields:
            raise ValueError("Manual metadata contains unsupported fields.")
        result: dict[str, Any] = {}
        for key, value in overrides.items():
            if key in string_fields:
                limit = 20_000 if key == "Overview" else 500
                if not isinstance(value, str) or len(value) > limit:
                    raise ValueError(f"Manual metadata field {key} must be a bounded string.")
                result[key] = value
            elif key in list_fields:
                if (
                    not isinstance(value, list) or len(value) > 100
                    or any(not isinstance(entry, str) or not entry.strip() or len(entry) > 200 for entry in value)
                ):
                    raise ValueError(f"Manual metadata field {key} must be a bounded string list.")
                result[key] = list(value)
            else:
                if not isinstance(value, (int, float)) or isinstance(value, bool):
                    raise ValueError("Manual community rating must be between 0 and 10.")
                try:
                    number = float(value)
                except (OverflowError, ValueError) as exc:
                    raise ValueError("Manual community rating must be between 0 and 10.") from exc
                if not math.isfinite(number) or not 0 <= number <= 10:
                    raise ValueError("Manual community rating must be between 0 and 10.")
                result[key] = number
        return result

    def get_fresh_catalog_items_for_identity(
        self, principal_scope: str, media_type: str, namespace: str, external_id: str,
        *, limit: int = 100,
    ) -> tuple[list[dict[str, Any]], bool]:
        """Find fresh, same-scope catalog rows claiming one exact work identity."""
        kind = media_type.casefold() if isinstance(media_type, str) else ""
        external_namespace = namespace.casefold() if isinstance(namespace, str) else ""
        value = external_id.strip() if isinstance(external_id, str) else ""
        supported = {
            "movie": {"tmdb", "imdb"},
            "series": {"tvdb", "tmdb"},
            "episode": {"tvdb"},
        }
        if not principal_scope.strip() or kind not in supported or external_namespace not in supported[kind]:
            raise ValueError("Catalog identity lookup requires a supported scoped media identity.")
        if not value or len(value) > 128 or not 1 <= limit <= 100:
            raise ValueError("Catalog identity lookup value or result limit is invalid.")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT provider,provider_item_id,principal_scope,title,title_key,media_type,release_year,"
                "provider_ids,raw_reference,source_revision,observed_at,freshness,metadata_overrides,"
                "identity_review_namespace,identity_review_value,identity_review_source_revision,"
                "identity_reviewed_by,identity_reviewed_at "
                "FROM provider_media_items AS item "
                "WHERE principal_scope=? AND media_type=? AND freshness='fresh' AND ("
                "EXISTS (SELECT 1 FROM json_each(item.provider_ids) AS id "
                "WHERE lower(id.key)=? AND CAST(id.value AS TEXT)=?) OR "
                "(item.identity_review_namespace=? AND item.identity_review_value=? "
                "AND item.identity_review_source_revision=item.source_revision)) "
                "ORDER BY provider,provider_item_id LIMIT ?",
                (principal_scope, kind, external_namespace, value, external_namespace, value, limit + 1),
            ).fetchall()
        truncated = len(rows) > limit
        return [self._row_to_item(row) for row in rows[:limit]], truncated

    def get_fresh_movie_items_for_tmdb_id(
        self, principal_scope: str, tmdb_id: str, *, limit: int = 100,
    ) -> list[dict[str, Any]]:
        """Find fresh movie catalog records by exact TMDB identity in one scope."""
        if not principal_scope.strip() or not tmdb_id.strip():
            return []
        if not 1 <= limit <= 1000:
            raise ValueError("Catalog identity result limit must be between 1 and 1000.")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT provider,provider_item_id,principal_scope,title,title_key,media_type,release_year,"
                "provider_ids,raw_reference,source_revision,observed_at,freshness,metadata_overrides,"
                "identity_review_namespace,identity_review_value,identity_review_source_revision,"
                "identity_reviewed_by,identity_reviewed_at "
                "FROM provider_media_items AS item "
                "WHERE principal_scope=? AND media_type='movie' AND freshness='fresh' "
                "AND (EXISTS (SELECT 1 FROM json_each(item.provider_ids) AS id "
                "WHERE lower(id.key)='tmdb' AND CAST(id.value AS TEXT)=?) OR "
                "(item.identity_review_namespace='tmdb' AND item.identity_review_value=? "
                "AND item.identity_review_source_revision=item.source_revision)) "
                "ORDER BY provider,provider_item_id LIMIT ?",
                (principal_scope, tmdb_id, tmdb_id, limit),
            ).fetchall()
        return [self._row_to_item(row) for row in rows]

    def list_delivery_offers_for_work(
        self, principal_scope: str, work_id: str, *, limit: int = 100,
    ) -> list[DeliveryOffer]:
        """Read bounded offer observations for one exact viewer and work identity."""
        if not principal_scope.strip() or not work_id.strip():
            return []
        if not 1 <= limit <= 1000:
            raise ValueError("Delivery offer result limit must be between 1 and 1000.")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT payload FROM media_delivery_offers "
                "WHERE principal_scope=? AND work_id=? ORDER BY observed_at DESC,offer_id LIMIT ?",
                (principal_scope, work_id, limit),
            ).fetchall()
        try:
            return [DeliveryOffer.from_dict(json.loads(row[0])) for row in rows]
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored delivery offer is malformed.") from exc

    def list_delivery_offers(
        self, principal_scope: str, *, limit: int = 1000,
    ) -> tuple[DeliveryOffer, ...]:
        """Read a bounded set of offer observations from one exact viewer scope."""
        if not principal_scope.strip():
            return ()
        if not 1 <= limit <= 1000:
            raise ValueError("Delivery offer result limit must be between 1 and 1000.")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT payload FROM media_delivery_offers WHERE principal_scope=? "
                "ORDER BY observed_at DESC,offer_id LIMIT ?", (principal_scope, limit + 1),
            ).fetchall()
        if len(rows) > limit:
            raise CatalogError("Scoped delivery offer inventory exceeds the policy planning bound.")
        try:
            return tuple(DeliveryOffer.from_dict(json.loads(row[0])) for row in rows)
        except (TypeError, ValueError, KeyError, json.JSONDecodeError) as exc:
            raise CatalogError("Stored delivery offer is malformed.") from exc

    def _cursor_secret(self) -> bytes:
        with closing(self._connect()) as db:
            row = db.execute("SELECT value FROM media_index_meta WHERE key='cursor_secret'").fetchone()
        if row is None:
            raise CatalogError("Catalog cursor signing key is unavailable.")
        try:
            return bytes.fromhex(row[0])
        except ValueError as exc:
            raise CatalogError("Catalog cursor signing key is invalid.") from exc

    @staticmethod
    def _encode_cursor(payload: dict[str, Any], secret: bytes) -> str:
        body = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode()
        signature = hmac.new(secret, body, hashlib.sha256).digest()
        return base64.urlsafe_b64encode(body).rstrip(b"=").decode() + "." + \
            base64.urlsafe_b64encode(signature).rstrip(b"=").decode()

    @staticmethod
    def _decode_cursor(cursor: str, secret: bytes) -> dict[str, Any]:
        if not isinstance(cursor, str) or len(cursor) > 8192 or cursor.count(".") != 1:
            raise InvalidCatalogCursor("Catalog cursor is malformed.")
        encoded, signature = cursor.split(".", 1)
        try:
            body = base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4))
            supplied = base64.urlsafe_b64decode(signature + "=" * (-len(signature) % 4))
            expected = hmac.new(secret, body, hashlib.sha256).digest()
            payload = json.loads(body)
        except (ValueError, binascii.Error, json.JSONDecodeError) as exc:
            raise InvalidCatalogCursor("Catalog cursor is malformed.") from exc
        if not hmac.compare_digest(supplied, expected) or not isinstance(payload, dict):
            raise InvalidCatalogCursor("Catalog cursor signature is invalid.")
        return payload

    @staticmethod
    def _row_to_item(row: tuple[Any, ...]) -> dict[str, Any]:
        provider_ids = json.loads(row[7])
        raw_reference = json.loads(row[8])
        overrides = json.loads(row[12]) if len(row) > 12 else {}
        if not isinstance(raw_reference, dict) or not isinstance(overrides, dict):
            raise CatalogError("Stored catalog metadata is malformed.")
        item = {
            "provider": row[0], "provider_item_id": row[1], "principal_scope": row[2],
            "title": row[3], "media_type": row[5], "release_year": row[6],
            "provider_ids": provider_ids, "raw_reference": raw_reference,
            "metadata_overrides": overrides,
            "metadata": {"Name": row[3], **raw_reference, **overrides},
            "source_revision": row[9], "observed_at": row[10], "freshness": row[11],
        }
        identity_review = None
        reviewed_ids = None
        if (
            len(row) >= 18 and row[13] and row[14]
            and row[15] == row[9] and row[16] and row[17]
        ):
            reviewed_ids = {"namespace": row[13], "value": row[14]}
            identity_review = {
                "namespace": row[13], "external_id": row[14],
                "source_revision": row[15], "reviewed_by": row[16], "reviewed_at": row[17],
            }
        item["reviewed_identity"] = identity_review
        item["media_identity"] = project_media_identity(
            row[0], row[1], row[5], provider_ids, reviewed_ids,
        )
        return item

    def sync_state(self, provider: str, principal_scope: str) -> dict[str, Any] | None:
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT cursor,completed_at,last_full_scan_at,checked_at,state,error,snapshot_revision FROM media_sync_state "
                "WHERE provider=? AND principal_scope=?", (provider, principal_scope),
            ).fetchone()
        if row is None:
            return None
        return dict(zip(("cursor", "completed_at", "last_full_scan_at", "checked_at", "state", "error", "snapshot_revision"), row))

    def get_offer_discovery_position(self, principal_scope: str) -> tuple[int, str | None] | None:
        if not principal_scope.strip():
            return None
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT catalog_revision,after_provider_item_id FROM media_offer_discovery_state "
                "WHERE principal_scope=?", (principal_scope,),
            ).fetchone()
        return (int(row[0]), row[1]) if row is not None else None

    def list_fresh_jellyfin_items_for_offer_discovery(
        self,
        principal_scope: str,
        *,
        after_provider_item_id: str | None,
        expected_catalog_revision: int,
        limit: int = 20,
    ) -> tuple[tuple[dict[str, Any], ...], str | None, int]:
        """Read one keyset page from a complete, revision-bound catalog sync."""
        if not principal_scope.strip() or expected_catalog_revision < 1:
            raise ValueError("Offer discovery requires a viewer scope and catalog revision.")
        if not 1 <= limit <= 100:
            raise ValueError("Offer discovery page must contain 1 to 100 catalog items.")
        with closing(self._connect()) as db:
            db.execute("BEGIN")
            sync = db.execute(
                "SELECT state,snapshot_revision FROM media_sync_state "
                "WHERE provider='jellyfin' AND principal_scope=?", (principal_scope,),
            ).fetchone()
            if (
                sync is None or sync[0] != "complete"
                or int(sync[1]) != expected_catalog_revision
            ):
                raise StaleCatalogCursor("Jellyfin catalog changed during offer discovery.")
            params: list[Any] = [principal_scope]
            after_clause = ""
            if after_provider_item_id is not None:
                after_clause = " AND provider_item_id>?"
                params.append(after_provider_item_id)
            rows = db.execute(
                "SELECT provider,provider_item_id,principal_scope,title,title_key,media_type,release_year,"
                "provider_ids,raw_reference,source_revision,observed_at,freshness,metadata_overrides,"
                "identity_review_namespace,identity_review_value,identity_review_source_revision,"
                "identity_reviewed_by,identity_reviewed_at "
                "FROM provider_media_items WHERE provider='jellyfin' AND principal_scope=? "
                "AND freshness='fresh' AND media_type IN ('movie','episode')" + after_clause +
                " ORDER BY provider_item_id LIMIT ?",
                [*params, limit + 1],
            ).fetchall()
            revision = int(sync[1])
        page = rows[:limit]
        next_after = page[-1][1] if len(rows) > limit and page else None
        return tuple(self._row_to_item(row) for row in page), next_after, revision

    def set_offer_discovery_position(
        self,
        principal_scope: str,
        *,
        catalog_revision: int,
        after_provider_item_id: str | None,
        at: datetime | None = None,
    ) -> None:
        now = at or datetime.now(timezone.utc)
        if not principal_scope.strip() or catalog_revision < 1:
            raise ValueError("Offer discovery cursor requires a viewer and positive catalog revision.")
        if now.tzinfo is None or now.utcoffset() is None:
            raise ValueError("Offer discovery cursor time must include a timezone.")
        with closing(self._connect()) as db, db:
            db.execute("BEGIN IMMEDIATE")
            sync = db.execute(
                "SELECT state,snapshot_revision FROM media_sync_state "
                "WHERE provider='jellyfin' AND principal_scope=?", (principal_scope,),
            ).fetchone()
            if (
                sync is None or sync[0] != "complete"
                or int(sync[1]) != catalog_revision
            ):
                raise StaleCatalogCursor("Jellyfin catalog changed before offer discovery cursor commit.")
            db.execute(
                "INSERT INTO media_offer_discovery_state "
                "(principal_scope,catalog_revision,after_provider_item_id,updated_at) VALUES (?,?,?,?) "
                "ON CONFLICT(principal_scope) DO UPDATE SET "
                "catalog_revision=excluded.catalog_revision,"
                "after_provider_item_id=excluded.after_provider_item_id,updated_at=excluded.updated_at",
                (
                    principal_scope, catalog_revision, after_provider_item_id,
                    now.astimezone(timezone.utc).isoformat(),
                ),
            )
