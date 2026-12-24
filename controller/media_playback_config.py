# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Shared path and schema preflight for the opt-in playback SQLite store.

The SQLite playback backend remains self-contained and owns its schema.  This
module imports the backend's sidecar/header constants and schema validator so
controller and service configuration checks cannot drift from the real store.
"""

from __future__ import annotations

import errno
import fcntl
import os
from pathlib import Path
import shutil
import sqlite3
import stat
import tempfile
import time
from typing import Iterable

try:  # package import (controller.media_playback_config)
    from . import media_playback_sqlite as _backend
except ImportError:  # pragma: no cover - direct module import from controller/
    import media_playback_sqlite as _backend  # type: ignore[no-redef]

PLAYBACK_DB_ENV = "OZMA_MEDIA_PLAYBACK_DB"
SQLITE_SIDECAR_SUFFIXES = _backend.SIDECAR_SUFFIXES
_SQLITE_HEADER = _backend._SQLITE_HEADER
_VALIDATION_TIMEOUT_SECONDS = min(
    float(getattr(_backend, "STORE_TIMEOUT_SECONDS", 10.0)), 10.0
)
_SIDECAR_LSTAT_RETRY_SECONDS = 0.25
_SIDECAR_LSTAT_RETRY_INTERVAL_SECONDS = 0.01


class PlaybackDatabaseConfigError(ValueError):
    """A configured shared playback database path is unsafe or unrecognized."""


def same_file_path(first: Path, second: Path) -> bool:
    try:
        if first.resolve(strict=False) == second.resolve(strict=False):
            return True
    except OSError:
        if first == second:
            return True
    if first.exists() and second.exists():
        try:
            return os.path.samefile(first, second)
        except OSError:
            return False
    return False


def sqlite_path_family(path: Path) -> tuple[Path, ...]:
    return (path, *(Path(f"{path}{suffix}") for suffix in SQLITE_SIDECAR_SUFFIXES))


def sqlite_family_collides(first: Path, second: Path) -> bool:
    return any(
        same_file_path(a, b)
        for a in sqlite_path_family(first)
        for b in sqlite_path_family(second)
    )


def _validate_schema_connection(connection: sqlite3.Connection) -> bool:
    try:
        _backend.SqlitePlaybackOwnerRegistry._validate_schema(connection)
    except (sqlite3.Error, OSError, _backend._base.PlaybackError, ValueError, TypeError):
        return False
    return True


def _connect_read_only(fd: int, *, immutable: bool) -> sqlite3.Connection:
    uri = f"file:/proc/self/fd/{fd}?mode=ro"
    if immutable:
        uri += "&immutable=1"
    connection = sqlite3.connect(uri, uri=True, timeout=1.0)
    connection.execute("PRAGMA busy_timeout=1000")
    connection.execute("PRAGMA query_only=ON")
    return connection


def _validate_schema_copy(path: Path) -> bool:
    """Validate a private temporary copy so live WAL files are never touched."""
    with tempfile.TemporaryDirectory(prefix="ozma-playback-preflight-") as directory:
        copy_path = Path(directory) / path.name
        try:
            shutil.copyfile(path, copy_path)
            for suffix in ("-wal", "-shm", "-journal"):
                sidecar = Path(f"{path}{suffix}")
                if sidecar.is_file():
                    shutil.copyfile(sidecar, Path(f"{copy_path}{suffix}"))
            os.chmod(copy_path, 0o600)
        except OSError:
            return False
        connection: sqlite3.Connection | None = None
        try:
            connection = sqlite3.connect(copy_path, timeout=1.0)
            connection.execute("PRAGMA query_only=ON")
            return _validate_schema_connection(connection)
        except sqlite3.Error:
            return False
        finally:
            if connection is not None:
                try:
                    connection.close()
                except sqlite3.Error:
                    pass


def _acquire_shared_lock(fd: int, label: str) -> None:
    deadline = time.monotonic() + _VALIDATION_TIMEOUT_SECONDS
    while True:
        try:
            fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
            return
        except OSError as exc:
            if (
                exc.errno in (errno.EACCES, errno.EAGAIN)
                and time.monotonic() < deadline
            ):
                time.sleep(0.01)
                continue
            raise PlaybackDatabaseConfigError(
                f"{label} is unavailable."
            ) from None


def _lstat_sidecar(path: Path, label: str) -> os.stat_result | None:
    """Return a stable sidecar lstat, tolerating SQLite unlink churn."""
    deadline = time.monotonic() + _SIDECAR_LSTAT_RETRY_SECONDS
    while True:
        try:
            info = path.lstat()
        except FileNotFoundError:
            return None
        except OSError:
            raise PlaybackDatabaseConfigError(
                f"{label} sidecar is unavailable."
            ) from None
        if (
            info.st_nlink != 0
            or stat.S_ISLNK(info.st_mode)
            or not stat.S_ISREG(info.st_mode)
        ):
            return info
        # An st_nlink==0 snapshot on a regular pathname can represent a
        # sidecar SQLite is unlinking while closing its connection.  Retry a
        # bounded fresh lstat; persistent nonzero links or symlinks are still
        # rejected by the caller.
        if time.monotonic() >= deadline:
            return info
        time.sleep(_SIDECAR_LSTAT_RETRY_INTERVAL_SECONDS)


def _validate_existing_database(path: Path, label: str) -> None:
    fd: int | None = None
    try:
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        try:
            fd = os.open(path, flags)
        except OSError:
            raise PlaybackDatabaseConfigError(f"{label} is unavailable.") from None
        info = os.fstat(fd)
        try:
            path_info = path.lstat()
        except OSError:
            raise PlaybackDatabaseConfigError(f"{label} is unavailable.") from None
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_mode & 0o077
            or info.st_nlink != 1
            or not stat.S_ISREG(path_info.st_mode)
            or (path_info.st_dev, path_info.st_ino) != (info.st_dev, info.st_ino)
        ):
            raise PlaybackDatabaseConfigError(
                f"{label} must be a private regular, non-symlink file."
            )
        _acquire_shared_lock(fd, label)
        info = os.fstat(fd)
        if info.st_size == 0:
            # Another controller may have created the empty file just before
            # taking the backend initialization lock.  The backend fails
            # closed on a pre-existing empty file once it owns that lock.
            return
        try:
            header = os.pread(fd, len(_SQLITE_HEADER), 0)
        except OSError:
            raise PlaybackDatabaseConfigError(f"{label} is unavailable.") from None
        if header != _SQLITE_HEADER:
            raise PlaybackDatabaseConfigError(
                f"{label} must not point to an unrelated or corrupt SQLite database."
            )
        recognized = False
        connection: sqlite3.Connection | None = None
        try:
            connection = _connect_read_only(fd, immutable=True)
            recognized = _validate_schema_connection(connection)
        except sqlite3.Error:
            recognized = False
        finally:
            if connection is not None:
                try:
                    connection.close()
                except sqlite3.Error:
                    pass
        if not recognized:
            # New schemas may still be only in an active WAL or journal while
            # another controller initializes the store.  Validate a temporary
            # copy so immutable mode does not return a stale main-file view and
            # the live/unrelated originals are never modified.
            has_live_sidecar = any(
                Path(f"{path}{suffix}").is_file()
                for suffix in ("-wal", "-journal")
            )
            if has_live_sidecar:
                recognized = _validate_schema_copy(path)
        if not recognized:
            raise PlaybackDatabaseConfigError(
                f"{label} must not point to an unrelated or corrupt SQLite database."
            )
    finally:
        if fd is not None:
            try:
                os.close(fd)
            except OSError:
                pass


def validate_existing_playback_database(
    path: Path, *, label: str = PLAYBACK_DB_ENV
) -> None:
    _validate_existing_database(path, label)


def validate_playback_database_path(
    path: Path,
    *,
    conflicts: Iterable[tuple[str, Path]] = (),
    label: str = PLAYBACK_DB_ENV,
) -> Path:
    """Validate an absolute private playback database path without creating it."""
    if not path.is_absolute():
        raise PlaybackDatabaseConfigError(
            f"{label} must be an absolute private database path."
        )
    parent = path.parent
    try:
        parent_info = parent.lstat()
    except OSError:
        raise PlaybackDatabaseConfigError(
            f"{label} parent directory is unavailable."
        ) from None
    if stat.S_ISLNK(parent_info.st_mode) or not stat.S_ISDIR(parent_info.st_mode):
        raise PlaybackDatabaseConfigError(f"{label} parent must be a real directory.")
    parent_mode = stat.S_IMODE(parent_info.st_mode)
    if parent_mode & 0o077 or parent_mode & 0o700 != 0o700:
        raise PlaybackDatabaseConfigError(
            f"{label} parent must be a private 0700 directory."
        )
    for other_name, other in conflicts:
        if sqlite_family_collides(path, other):
            raise PlaybackDatabaseConfigError(
                f"{label} must not reuse the {other_name} database or sidecar path."
            )
    try:
        info = path.lstat()
    except FileNotFoundError:
        info = None
    except OSError:
        raise PlaybackDatabaseConfigError(f"{label} is unavailable.") from None
    if info is not None:
        if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
            raise PlaybackDatabaseConfigError(
                f"{label} must be a regular, non-symlink file."
            )
        if stat.S_IMODE(info.st_mode) & 0o077:
            raise PlaybackDatabaseConfigError(
                f"{label} must be a private 0600 file."
            )
        if info.st_nlink != 1:
            raise PlaybackDatabaseConfigError(
                f"{label} must not be hard-linked to another file."
            )
    saw_sidecar = False
    for suffix in SQLITE_SIDECAR_SUFFIXES:
        sidecar = Path(f"{path}{suffix}")
        sidecar_info = _lstat_sidecar(sidecar, label)
        if sidecar_info is None:
            continue
        saw_sidecar = True
        if stat.S_ISLNK(sidecar_info.st_mode) or not stat.S_ISREG(sidecar_info.st_mode):
            raise PlaybackDatabaseConfigError(
                f"{label} sidecar must be a regular, non-symlink file."
            )
        if stat.S_IMODE(sidecar_info.st_mode) & 0o077:
            raise PlaybackDatabaseConfigError(
                f"{label} sidecar must be a private file."
            )
        if sidecar_info.st_nlink != 1:
            raise PlaybackDatabaseConfigError(
                f"{label} sidecar must not be hard-linked to another file."
            )
    if info is None and saw_sidecar:
        raise PlaybackDatabaseConfigError(
            f"{label} sidecar exists without its database file."
        )
    if info is not None:
        _validate_existing_database(path, label)
    return path


__all__ = [
    "PLAYBACK_DB_ENV",
    "SQLITE_SIDECAR_SUFFIXES",
    "PlaybackDatabaseConfigError",
    "same_file_path",
    "sqlite_path_family",
    "sqlite_family_collides",
    "validate_existing_playback_database",
    "validate_playback_database_path",
]
