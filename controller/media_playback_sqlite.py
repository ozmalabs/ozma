# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Shared, single-host SQLite playback-owner fencing registry.

``SqlitePlaybackOwnerRegistry(database_path: Path)`` is a drop-in
implementation of the public :class:`PlaybackOwnerRegistry` interface in
``controller/media_playback.py``.  It coordinates cooperating controller
processes on **one Linux host** through a private SQLite database on local
disk.  It does not provide multi-host, network-filesystem or controller
election guarantees.  The process-local registry remains the default when the
controller is not explicitly configured with this store.

Interface and semantics
-----------------------
The constructor is::

    SqlitePlaybackOwnerRegistry(
        database_path: Path,
        *,
        ttl_seconds: float = LEASE_TTL_SECONDS,
        max_sessions: int = MAX_SESSIONS,
        clock: Callable[[], float] | None = None,
    )

Public methods and their inputs, validation, return values and errors match
``PlaybackOwnerRegistry``:

* ``open_session(...) -> OpenedPlaybackSession``
* ``lookup_binding(...) -> PlaybackSessionBinding``
* ``active_owner_binding(...) -> PlaybackSessionBinding | None``
* ``invalidate_session(...) -> bool``
* ``record_event(...) -> PlaybackObservedState``
* ``read_session(...) -> PlaybackObservedState``

Persisted bindings carry the serializable ``offer_binding`` fields and
``offer=None``; callers such as ``controller/api.py`` reauthorize the exact
offer/grant from the media index and compare those fields.  Lease tokens are
returned once from ``open_session`` and only a SHA-256 digest is stored.
Observed state responses never include the token or its digest.

Fencing rules
-------------
* Every operation uses a private SQLite transaction (``BEGIN IMMEDIATE``), so
  concurrent worker processes serialize owner checks, generation allocation,
  heartbeat/event updates, releases and invalidation.  A partial unique index
  additionally permits at most one active writer per viewer and owner.
  Registry instances in the same process also share a per-path process-wide
  lock around initialization and transactions, so one instance cannot close a
  descriptor and release another instance's POSIX SQLite locks.  That lock map
  is reset after ``fork`` to avoid inheriting a deadlocked lock.
* The generation counter lives in the database and only increases, including
  across worker restarts and host reboots.
* Expiry uses the common Linux ``CLOCK_MONOTONIC`` value shared by processes
  on the same boot.  A boot identity (``/proc/sys/kernel/random/boot_id``) is
  recorded with the store and each session.  When the boot identity changes,
  all old sessions are expired and their writer slots released before the new
  epoch is accepted; monotonic values from different boots are never compared.
* Sessions are bounded by ``max_sessions``.  Expired, terminal and invalidated
  sessions are evicted in oldest-updated order; a full active store fails with
  ``PlaybackUnavailableError`` (503).
* The main database must be a single-link private regular file.  Its recorded
  device/inode identity is checked on every operation; runtime opens never use
  ``O_CREAT`` and refuse deletion or replacement.  ``-wal``, ``-shm`` and
  ``-journal`` sidecars must also be private, single-link regular files and
  are checked without blocking on FIFOs.  Existing nonempty databases are
  schema-validated read-only (immutable main-file read first) before any
  journal-mode or boot-epoch mutation, so unrelated databases are left
  unchanged.  The schema, metadata, counter, bindings and every loaded row are
  validated; malformed, corrupted or unexpected state fails closed with
  ``PlaybackUnavailableError`` rather than being repaired or reset.

The event state machine itself is shared with ``PlaybackOwnerRegistry`` via
``controller.media_playback`` and is not duplicated here.
"""

from __future__ import annotations

from contextlib import closing, contextmanager
import base64
from datetime import date, datetime
import errno
import fcntl
import json
import math
import os
from pathlib import Path
import re
import secrets
import sqlite3
import stat
import threading
import time
from typing import Any, Callable, Iterator
import weakref

try:  # package import (controller.media_playback_sqlite)
    from . import media_playback as _base
except ImportError:  # pragma: no cover - direct module import from controller/
    import media_playback as _base  # type: ignore[no-redef]

OpenedPlaybackSession = _base.OpenedPlaybackSession
PlaybackObservedState = _base.PlaybackObservedState
PlaybackSessionBinding = _base.PlaybackSessionBinding

SCHEMA_VERSION = 1
BOOT_ID_PATH = Path("/proc/sys/kernel/random/boot_id")
STORE_TIMEOUT_SECONDS = 10.0
INITIALIZE_RETRY_SECONDS = 2.0
_SIDECAR_CHECK_RETRY_SECONDS = 0.25
_SIDECAR_CHECK_RETRY_INTERVAL_SECONDS = 0.01
MAX_OFFER_BINDING_BYTES = 1024 * 1024
SIDECAR_SUFFIXES = ("-wal", "-shm", "-journal")
_SQLITE_HEADER = b"SQLite format 3\x00"
_MAX_BINDING_DEPTH = 64
_UUID_RE = re.compile(
    r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-"
    r"[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$"
)

_META_COLUMNS = {
    "singleton": "INTEGER",
    "schema_version": "INTEGER",
    "generation": "INTEGER",
    "boot_epoch": "TEXT",
}
_SESSION_COLUMNS = (
    "session_id",
    "generation",
    "token_digest",
    "principal_scope",
    "principal_user_id",
    "owner_id",
    "encoder_id",
    "destination_id",
    "offer_id",
    "grant_id",
    "offer_binding",
    "state",
    "last_sequence",
    "position_ms",
    "active",
    "expired",
    "invalidated",
    "boot_epoch",
    "created_at",
    "updated_at",
    "expires_at",
)
_SESSION_COLUMN_TYPES = {
    "session_id": "TEXT",
    "generation": "INTEGER",
    "token_digest": "BLOB",
    "principal_scope": "TEXT",
    "principal_user_id": "TEXT",
    "owner_id": "TEXT",
    "encoder_id": "TEXT",
    "destination_id": "TEXT",
    "offer_id": "TEXT",
    "grant_id": "TEXT",
    "offer_binding": "TEXT",
    "state": "TEXT",
    "last_sequence": "INTEGER",
    "position_ms": "INTEGER",
    "active": "INTEGER",
    "expired": "INTEGER",
    "invalidated": "INTEGER",
    "boot_epoch": "TEXT",
    "created_at": "REAL",
    "updated_at": "REAL",
    "expires_at": "REAL",
}
_SESSION_SELECT = ", ".join(_SESSION_COLUMNS)
_REQUIRED_INDEXES = frozenset({
    "playback_owner_sessions_generation_idx",
    "playback_owner_sessions_active_owner_idx",
    "playback_owner_sessions_inactive_idx",
})
_ALLOWED_STATES = frozenset({_base.INITIAL_STATE}) | (
    _base.PLAYBACK_EVENTS - {"heartbeat", "seeked"}
)

# SQLite's POSIX record locks are process-wide and closing any descriptor for
# an inode can release the process's locks for that inode.  Two registry
# instances in one process must therefore serialize initialization and
# transactions per database path.  The lock map is reset after fork because
# an RLock held by another parent thread is not owned by the child thread.
_PROCESS_LOCKS: weakref.WeakValueDictionary[str, threading.RLock] = (
    weakref.WeakValueDictionary()
)
_PROCESS_LOCKS_GUARD = threading.Lock()
_PROCESS_LOCKS_PID = os.getpid()


def _reset_process_locks_after_fork() -> None:
    global _PROCESS_LOCKS, _PROCESS_LOCKS_GUARD, _PROCESS_LOCKS_PID
    _PROCESS_LOCKS = weakref.WeakValueDictionary()
    _PROCESS_LOCKS_GUARD = threading.Lock()
    _PROCESS_LOCKS_PID = os.getpid()


if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=_reset_process_locks_after_fork)


def _process_lock_key(path: Path) -> str:
    return os.path.normcase(os.path.realpath(os.path.abspath(os.fspath(path))))


def _process_lock_for_path(path: Path) -> threading.RLock:
    """Return the process-wide lock shared by all instances for one path."""
    if _PROCESS_LOCKS_PID != os.getpid():
        _reset_process_locks_after_fork()
    guard = _PROCESS_LOCKS_GUARD
    key = _process_lock_key(path)
    with guard:
        lock = _PROCESS_LOCKS.get(key)
        if lock is None:
            lock = threading.RLock()
            _PROCESS_LOCKS[key] = lock
        return lock


def _current_boot_epoch() -> str:
    """Read the Linux boot identity; fail closed if it is unavailable."""
    try:
        raw = BOOT_ID_PATH.read_text(encoding="ascii").strip()
    except (OSError, UnicodeError):
        raise _base.PlaybackUnavailableError(
            "Playback boot identity is unavailable"
        ) from None
    if not _UUID_RE.fullmatch(raw):
        raise _base.PlaybackUnavailableError(
            "Playback boot identity is unavailable"
        )
    return raw


def _malformed() -> _base.PlaybackUnavailableError:
    return _base.PlaybackUnavailableError("Playback owner session state is malformed")


class _PendingInitialization(Exception):
    """Another process created the empty database and is initializing it."""


def _is_int(value: Any) -> bool:
    return type(value) is int


def _finite_number(value: Any) -> float:
    if (
        isinstance(value, bool)
        or not isinstance(value, (int, float))
        or not math.isfinite(float(value))
    ):
        raise _malformed()
    return float(value)


def _boot_epoch_value(value: Any) -> str:
    if (
        type(value) is not str
        or not _UUID_RE.fullmatch(value)
        or any(ord(char) < 32 or ord(char) == 127 for char in value)
        or any(0xD800 <= ord(char) <= 0xDFFF for char in value)
    ):
        raise _malformed()
    return value


def _encode_binding_value(value: Any, depth: int = 0) -> Any:
    if depth > _MAX_BINDING_DEPTH:
        raise _base.PlaybackValidationError("offer binding is invalid")
    if value is None:
        return ["none"]
    if type(value) is bool:
        return ["bool", value]
    if type(value) is int:
        return ["int", value]
    if type(value) is float:
        if not math.isfinite(value):
            raise _base.PlaybackValidationError("offer binding is invalid")
        return ["float", value]
    if type(value) is str:
        return ["str", value]
    if type(value) is bytes:
        return ["bytes", base64.b64encode(value).decode("ascii")]
    if type(value) is datetime:
        return ["datetime", value.isoformat()]
    if type(value) is date:
        return ["date", value.isoformat()]
    if type(value) is tuple:
        return ["tuple", [_encode_binding_value(item, depth + 1) for item in value]]
    if type(value) is list:
        return ["list", [_encode_binding_value(item, depth + 1) for item in value]]
    if type(value) is dict:
        pairs = []
        for key, item in value.items():
            pairs.append([
                _encode_binding_value(key, depth + 1),
                _encode_binding_value(item, depth + 1),
            ])
        return ["dict", pairs]
    raise _base.PlaybackValidationError("offer binding is invalid")


def _reject_json_constant(_value: str) -> Any:
    raise ValueError("invalid JSON constant")


def _decode_binding_value(value: Any, depth: int = 0) -> Any:
    if depth > _MAX_BINDING_DEPTH:
        raise _malformed()
    if type(value) is not list or not value or type(value[0]) is not str:
        raise _malformed()
    tag = value[0]
    if tag == "none":
        if len(value) != 1:
            raise _malformed()
        return None
    if len(value) != 2:
        raise _malformed()
    payload = value[1]
    if tag == "bool":
        if type(payload) is not bool:
            raise _malformed()
        return payload
    if tag == "int":
        if _is_int(payload) is False:
            raise _malformed()
        return payload
    if tag == "float":
        if (
            isinstance(payload, bool)
            or not isinstance(payload, (int, float))
            or not math.isfinite(float(payload))
        ):
            raise _malformed()
        return float(payload)
    if tag == "str":
        if type(payload) is not str:
            raise _malformed()
        return payload
    if tag == "bytes":
        if type(payload) is not str:
            raise _malformed()
        try:
            return base64.b64decode(payload.encode("ascii"), validate=True)
        except (ValueError, UnicodeError):
            raise _malformed() from None
    if tag == "datetime":
        if type(payload) is not str or len(payload) > 128:
            raise _malformed()
        try:
            return datetime.fromisoformat(payload)
        except ValueError:
            raise _malformed() from None
    if tag == "date":
        if type(payload) is not str or len(payload) > 64:
            raise _malformed()
        try:
            return date.fromisoformat(payload)
        except ValueError:
            raise _malformed() from None
    if tag in {"tuple", "list"}:
        if type(payload) is not list:
            raise _malformed()
        items = [_decode_binding_value(item, depth + 1) for item in payload]
        return tuple(items) if tag == "tuple" else items
    if tag == "dict":
        if type(payload) is not list:
            raise _malformed()
        result: dict[Any, Any] = {}
        for pair in payload:
            if type(pair) is not list or len(pair) != 2:
                raise _malformed()
            key = _decode_binding_value(pair[0], depth + 1)
            item = _decode_binding_value(pair[1], depth + 1)
            try:
                result[key] = item
            except TypeError:
                raise _malformed() from None
        return result
    raise _malformed()


def _encode_offer_binding(binding: tuple[tuple[str, Any], ...]) -> str:
    try:
        encoded = json.dumps(
            {
                "version": SCHEMA_VERSION,
                "binding": _encode_binding_value(binding),
            },
            ensure_ascii=True,
            allow_nan=False,
            separators=(",", ":"),
            sort_keys=True,
        )
    except _base.PlaybackError:
        raise
    except (TypeError, ValueError, RecursionError):
        raise _base.PlaybackValidationError("offer binding is invalid") from None
    if len(encoded) > MAX_OFFER_BINDING_BYTES:
        raise _base.PlaybackValidationError("offer binding is invalid")
    return encoded


def _decode_offer_binding(text: Any, offer_id: str) -> tuple[tuple[str, Any], ...]:
    if type(text) is not str or len(text) > MAX_OFFER_BINDING_BYTES:
        raise _malformed()
    try:
        parsed = json.loads(text, parse_constant=_reject_json_constant)
    except (json.JSONDecodeError, ValueError, RecursionError):
        raise _malformed() from None
    if (
        type(parsed) is not dict
        or set(parsed) != {"version", "binding"}
        or _is_int(parsed.get("version")) is False
        or parsed["version"] != SCHEMA_VERSION
    ):
        raise _malformed()
    binding = _decode_binding_value(parsed["binding"])
    if type(binding) is not tuple:
        raise _malformed()
    pairs: list[tuple[str, Any]] = []
    seen: set[str] = set()
    for item in binding:
        if type(item) is not tuple or len(item) != 2:
            raise _malformed()
        key, value = item
        if type(key) is not str or not key or key in seen:
            raise _malformed()
        seen.add(key)
        pairs.append((key, value))
    if dict(pairs).get("offer_id") != offer_id:
        raise _malformed()
    return tuple(pairs)


class SqlitePlaybackOwnerRegistry:
    """SQLite-backed, same-host lease/session state for cooperating workers."""

    def __init__(
        self,
        database_path: Path,
        *,
        ttl_seconds: float = _base.LEASE_TTL_SECONDS,
        max_sessions: int = _base.MAX_SESSIONS,
        clock: Callable[[], float] | None = None,
    ) -> None:
        ttl = _base._validate_registry_options(ttl_seconds, max_sessions, clock)
        if not isinstance(database_path, (str, os.PathLike)):
            raise ValueError("Playback database path is required.")
        path = Path(database_path)
        if not str(path) or str(path) == ".":
            raise ValueError("Playback database path is required.")
        self.database_path = path
        self.path = path
        self.ttl_seconds = ttl
        self.max_sessions = max_sessions
        self.clock = clock
        self._boot_epoch = _current_boot_epoch()
        self._identity: tuple[int, int] | None = None
        self._initialize()

    def _process_lock(self) -> threading.RLock:
        # Resolve dynamically so a forked child never uses an inherited RLock
        # whose state belonged to a thread that no longer exists.
        return _process_lock_for_path(self.database_path)

    # ------------------------------------------------------------------
    # Storage and schema handling
    # ------------------------------------------------------------------
    @staticmethod
    def _main_stat_is_safe(info: os.stat_result) -> bool:
        return (
            stat.S_ISREG(info.st_mode)
            and not info.st_mode & 0o077
            and info.st_nlink == 1
        )

    def _open_main_fd(
        self,
        *,
        allow_create: bool,
        expected_identity: tuple[int, int] | None = None,
    ) -> tuple[int, bool]:
        flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
        created = False
        fd: int | None = None
        try:
            try:
                fd = os.open(self.database_path, flags)
            except FileNotFoundError:
                if not allow_create:
                    raise _base.PlaybackUnavailableError(
                        "Playback owner session store is unavailable"
                    ) from None
                try:
                    fd = os.open(
                        self.database_path,
                        flags | os.O_CREAT | os.O_EXCL,
                        0o600,
                    )
                    created = True
                except FileExistsError:
                    fd = os.open(self.database_path, flags)
        except _base.PlaybackError:
            raise
        except OSError:
            raise _base.PlaybackUnavailableError(
                "Playback owner session store is unavailable"
            ) from None
        assert fd is not None
        try:
            info = os.fstat(fd)
            if not self._main_stat_is_safe(info):
                raise _base.PlaybackUnavailableError(
                    "Playback owner session store must be private to the local operator"
                )
            identity = (info.st_dev, info.st_ino)
            if expected_identity is not None and identity != expected_identity:
                raise _base.PlaybackUnavailableError(
                    "Playback owner session store identity changed"
                )
            self._verify_path_identity(fd)
            return fd, created
        except Exception:
            os.close(fd)
            raise

    def _verify_path_identity(self, fd: int) -> None:
        try:
            info = os.fstat(fd)
            path_info = os.lstat(self.database_path)
        except OSError:
            raise _base.PlaybackUnavailableError(
                "Playback owner session store is unavailable"
            ) from None
        if (
            not self._main_stat_is_safe(info)
            or not stat.S_ISREG(path_info.st_mode)
            or (path_info.st_dev, path_info.st_ino) != (info.st_dev, info.st_ino)
        ):
            raise _base.PlaybackUnavailableError(
                "Playback owner session store identity changed"
            )

    def _check_sidecars(self) -> None:
        for suffix in SIDECAR_SUFFIXES:
            sidecar = Path(f"{self.database_path}{suffix}")
            deadline = time.monotonic() + _SIDECAR_CHECK_RETRY_SECONDS
            while True:
                try:
                    sidecar_fd = os.open(
                        sidecar,
                        os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
                    )
                except FileNotFoundError:
                    break
                except OSError:
                    raise _base.PlaybackUnavailableError(
                        "Playback owner session store sidecar is unavailable"
                    ) from None
                try:
                    sidecar_info = os.fstat(sidecar_fd)
                    if (
                        sidecar_info.st_nlink == 0
                        and stat.S_ISREG(sidecar_info.st_mode)
                        and time.monotonic() < deadline
                    ):
                        # SQLite can unlink closed WAL/SHM sidecars between
                        # open and fstat; retry a bounded fresh snapshot.
                        time.sleep(_SIDECAR_CHECK_RETRY_INTERVAL_SECONDS)
                        continue
                    try:
                        path_info = os.lstat(sidecar)
                    except FileNotFoundError:
                        if time.monotonic() < deadline:
                            time.sleep(_SIDECAR_CHECK_RETRY_INTERVAL_SECONDS)
                            continue
                        break
                    except OSError:
                        raise _base.PlaybackUnavailableError(
                            "Playback owner session store sidecar is unavailable"
                        ) from None
                    if (
                        not stat.S_ISREG(sidecar_info.st_mode)
                        or sidecar_info.st_mode & 0o077
                        or sidecar_info.st_nlink != 1
                        or not stat.S_ISREG(path_info.st_mode)
                        or (path_info.st_dev, path_info.st_ino)
                        != (sidecar_info.st_dev, sidecar_info.st_ino)
                    ):
                        raise _base.PlaybackUnavailableError(
                            "Playback owner session store sidecars must be private"
                        )
                finally:
                    os.close(sidecar_fd)
                break

    def _sidecar_is_nonempty(self, suffix: str) -> bool:
        path = Path(f"{self.database_path}{suffix}")
        try:
            info = os.lstat(path)
        except FileNotFoundError:
            return False
        except OSError:
            raise _base.PlaybackUnavailableError(
                "Playback owner session store sidecar is unavailable"
            ) from None
        return stat.S_ISREG(info.st_mode) and info.st_size > 0

    def _connect_fd(
        self,
        fd: int,
        *,
        mode: str,
        immutable: bool = False,
    ) -> sqlite3.Connection:
        uri = f"file:/proc/self/fd/{fd}?mode={mode}"
        if immutable:
            uri += "&immutable=1"
        db: sqlite3.Connection | None = None
        try:
            db = sqlite3.connect(
                uri,
                uri=True,
                timeout=STORE_TIMEOUT_SECONDS,
            )
            db.execute(f"PRAGMA busy_timeout={int(STORE_TIMEOUT_SECONDS * 1000)}")
            if mode == "ro":
                db.execute("PRAGMA query_only=ON")
            else:
                db.execute("PRAGMA foreign_keys=ON")
                db.execute("PRAGMA synchronous=FULL")
            return db
        except (OSError, sqlite3.Error):
            if db is not None:
                try:
                    db.close()
                except sqlite3.Error:
                    pass
            raise _base.PlaybackUnavailableError(
                "Playback owner session store is unavailable"
            ) from None

    @staticmethod
    def _close_db(db: sqlite3.Connection | None) -> None:
        if db is not None:
            try:
                db.close()
            except sqlite3.Error:
                pass

    @staticmethod
    def _set_wal(db: sqlite3.Connection) -> None:
        deadline = time.monotonic() + STORE_TIMEOUT_SECONDS
        while True:
            try:
                mode = db.execute("PRAGMA journal_mode=WAL").fetchone()
                break
            except sqlite3.OperationalError as exc:
                detail = str(exc).lower()
                if (
                    ("locked" in detail or "busy" in detail)
                    and time.monotonic() < deadline
                ):
                    time.sleep(0.01)
                    continue
                raise
        if mode is None or str(mode[0]).lower() != "wal":
            raise _base.PlaybackUnavailableError(
                "Playback owner session store is unavailable"
            )

    @staticmethod
    def _acquire_store_lock(fd: int) -> None:
        deadline = time.monotonic() + STORE_TIMEOUT_SECONDS
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return
            except OSError as exc:
                if (
                    exc.errno in (errno.EACCES, errno.EAGAIN)
                    and time.monotonic() < deadline
                ):
                    time.sleep(0.01)
                    continue
                raise _base.PlaybackUnavailableError(
                    "Playback owner session store is unavailable"
                ) from None

    @contextmanager
    def _transaction(self) -> Iterator[sqlite3.Connection]:
        with self._process_lock():
            fd, _created = self._open_main_fd(
                allow_create=False,
                expected_identity=self._identity,
            )
            db: sqlite3.Connection | None = None
            try:
                # Initialization reads immutable pages outside SQLite locking.
                # Exclude it through commit and the last-close WAL checkpoint
                # so its metadata and session queries see the same generation.
                self._acquire_store_lock(fd)
                self._verify_path_identity(fd)
                # Check sidecars before SQLite opens any descriptors.  Closing
                # a freshly opened -shm descriptor while SQLite holds POSIX
                # locks on that inode would release the process's locks.
                self._check_sidecars()
                db = self._connect_fd(fd, mode="rw")
                self._verify_path_identity(fd)
                try:
                    db.execute("BEGIN IMMEDIATE")
                    yield db
                    db.commit()
                except _base.PlaybackError:
                    try:
                        db.rollback()
                    except sqlite3.Error:
                        pass
                    raise
                except (sqlite3.Error, OSError, ValueError, TypeError, KeyError, OverflowError):
                    try:
                        db.rollback()
                    except sqlite3.Error:
                        pass
                    raise _base.PlaybackUnavailableError(
                        "Playback owner session store is unavailable"
                    ) from None
                except Exception:
                    try:
                        db.rollback()
                    except sqlite3.Error:
                        pass
                    raise _base.PlaybackUnavailableError(
                        "Playback owner session store is unavailable"
                    ) from None
            finally:
                self._close_db(db)
                try:
                    os.close(fd)
                except OSError:
                    pass

    @staticmethod
    def _create_schema(db: sqlite3.Connection, boot_epoch: str) -> None:
        db.execute(
            """
            CREATE TABLE playback_owner_meta (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                schema_version INTEGER NOT NULL,
                generation INTEGER NOT NULL,
                boot_epoch TEXT NOT NULL
            )
            """
        )
        db.execute(
            """
            CREATE TABLE playback_owner_sessions (
                session_id TEXT PRIMARY KEY,
                generation INTEGER NOT NULL,
                token_digest BLOB NOT NULL,
                principal_scope TEXT NOT NULL,
                principal_user_id TEXT NOT NULL,
                owner_id TEXT NOT NULL,
                encoder_id TEXT NOT NULL,
                destination_id TEXT NOT NULL,
                offer_id TEXT NOT NULL,
                grant_id TEXT,
                offer_binding TEXT NOT NULL,
                state TEXT NOT NULL,
                last_sequence INTEGER,
                position_ms INTEGER NOT NULL,
                active INTEGER NOT NULL,
                expired INTEGER NOT NULL,
                invalidated INTEGER NOT NULL,
                boot_epoch TEXT NOT NULL,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL,
                expires_at REAL NOT NULL
            )
            """
        )
        db.execute(
            """
            CREATE UNIQUE INDEX playback_owner_sessions_generation_idx
                ON playback_owner_sessions(generation)
            """
        )
        db.execute(
            """
            CREATE UNIQUE INDEX playback_owner_sessions_active_owner_idx
                ON playback_owner_sessions(
                    principal_scope, principal_user_id, owner_id
                )
                WHERE active = 1
            """
        )
        db.execute(
            """
            CREATE INDEX playback_owner_sessions_inactive_idx
                ON playback_owner_sessions(
                    active, updated_at, created_at, session_id
                )
            """
        )
        db.execute(
            """
            INSERT INTO playback_owner_meta(
                singleton, schema_version, generation, boot_epoch
            ) VALUES (1, ?, 0, ?)
            """,
            (SCHEMA_VERSION, boot_epoch),
        )

    @staticmethod
    def _validate_table_columns(
        db: sqlite3.Connection,
        table: str,
        expected: dict[str, str],
    ) -> None:
        rows = db.execute(f"PRAGMA table_info({table})").fetchall()
        actual = {row[1]: str(row[2]).upper() for row in rows}
        if actual != expected:
            raise _malformed()

    @classmethod
    def _validate_schema(cls, db: sqlite3.Connection) -> None:
        tables = {
            row[0]
            for row in db.execute(
                "SELECT name FROM sqlite_master "
                "WHERE type='table' AND name NOT LIKE 'sqlite_%'"
            ).fetchall()
        }
        if tables != {"playback_owner_meta", "playback_owner_sessions"}:
            raise _malformed()
        other_objects = db.execute(
            "SELECT COUNT(*) FROM sqlite_master "
            "WHERE type NOT IN ('table', 'index') "
            "AND name NOT LIKE 'sqlite_%'"
        ).fetchone()[0]
        if other_objects != 0:
            raise _malformed()
        cls._validate_table_columns(db, "playback_owner_meta", _META_COLUMNS)
        cls._validate_table_columns(
            db, "playback_owner_sessions", _SESSION_COLUMN_TYPES,
        )
        indexes = {
            row[0]
            for row in db.execute(
                "SELECT name FROM sqlite_master "
                "WHERE type='index' AND tbl_name='playback_owner_sessions' "
                "AND sql IS NOT NULL"
            ).fetchall()
        }
        if indexes != _REQUIRED_INDEXES:
            raise _malformed()

    def _validate_existing_read_only(
        self,
        db: sqlite3.Connection,
    ) -> None:
        self._validate_schema(db)
        self._read_meta(db, allow_other_boot=True)
        rows = db.execute(
            f"SELECT {_SESSION_SELECT} FROM playback_owner_sessions"
        ).fetchall()
        for row in rows:
            self._parse_session_row(row)

    def _apply_existing_boot_state(self, db: sqlite3.Connection) -> None:
        generation, meta_boot = self._read_meta(db, allow_other_boot=True)
        rows = db.execute(
            f"SELECT {_SESSION_SELECT} FROM playback_owner_sessions"
        ).fetchall()
        parsed = [self._parse_session_row(row) for row in rows]
        if meta_boot != self._boot_epoch:
            # Monotonic values from another boot are not comparable: expire
            # every previous session before accepting writes.
            db.execute(
                "UPDATE playback_owner_sessions SET active=0, expired=1"
            )
            cursor = db.execute(
                "UPDATE playback_owner_meta SET boot_epoch=? "
                "WHERE singleton=1 AND generation=?",
                (self._boot_epoch, generation),
            )
            if cursor.rowcount != 1:
                raise _malformed()
        else:
            for lease, row_boot in parsed:
                if row_boot != self._boot_epoch:
                    db.execute(
                        "UPDATE playback_owner_sessions "
                        "SET active=0, expired=1 WHERE session_id=?",
                        (lease.session_id,),
                    )

    @staticmethod
    def _rollback_quietly(db: sqlite3.Connection | None) -> None:
        if db is not None:
            try:
                db.rollback()
            except sqlite3.Error:
                pass

    def _initialize(self) -> None:
        deadline = time.monotonic() + INITIALIZE_RETRY_SECONDS
        while True:
            with self._process_lock():
                try:
                    self._initialize_locked()
                    return
                except _PendingInitialization:
                    pass
            if time.monotonic() >= deadline:
                raise _base.PlaybackUnavailableError(
                    "Playback owner session store is unrecognized"
                ) from None
            time.sleep(0.01)

    def _initialize_locked(self) -> None:
        fd, created = self._open_main_fd(allow_create=True)
        db: sqlite3.Connection | None = None
        try:
            try:
                self._acquire_store_lock(fd)
                self._verify_path_identity(fd)
                self._check_sidecars()
                info = os.fstat(fd)
                if info.st_size == 0:
                    if not created:
                        # A concurrent creator may have published the empty
                        # file but not yet acquired the init flock.  Release
                        # and retry; after the bounded deadline an existing
                        # empty unrecognized file still fails closed unchanged.
                        raise _PendingInitialization()
                    db = self._connect_fd(fd, mode="rw")
                    self._set_wal(db)
                    db.execute("BEGIN IMMEDIATE")
                    tables = db.execute(
                        "SELECT COUNT(*) FROM sqlite_master "
                        "WHERE name NOT LIKE 'sqlite_%'"
                    ).fetchone()[0]
                    if tables != 0:
                        raise _malformed()
                    self._create_schema(db, self._boot_epoch)
                    db.commit()
                    self._close_db(db)
                    db = None
                else:
                    if os.pread(fd, len(_SQLITE_HEADER), 0) != _SQLITE_HEADER:
                        raise _base.PlaybackUnavailableError(
                            "Playback owner session store is unrecognized"
                        )
                    # Validate the main-file schema read-only with immutable
                    # mode first, so an unrecognized database is rejected
                    # without creating sidecars or changing journal mode.
                    schema_db = self._connect_fd(
                        fd, mode="ro", immutable=True,
                    )
                    try:
                        self._validate_schema(schema_db)
                    finally:
                        self._close_db(schema_db)
                    live_wal_or_journal = (
                        self._sidecar_is_nonempty("-wal")
                        or self._sidecar_is_nonempty("-journal")
                    )
                    # A recognized database may have live WAL data that only
                    # the normal read-only view can validate.
                    ro = self._connect_fd(
                        fd,
                        mode="ro",
                        immutable=not live_wal_or_journal,
                    )
                    try:
                        self._validate_existing_read_only(ro)
                    finally:
                        self._close_db(ro)
                    self._verify_path_identity(fd)
                    self._check_sidecars()
                    db = self._connect_fd(fd, mode="rw")
                    current = db.execute("PRAGMA journal_mode").fetchone()
                    if current is None or str(current[0]).lower() != "wal":
                        self._set_wal(db)
                    db.execute("BEGIN IMMEDIATE")
                    self._validate_schema(db)
                    self._apply_existing_boot_state(db)
                    db.commit()
                    self._close_db(db)
                    db = None
                self._verify_path_identity(fd)
                self._check_sidecars()
                final_info = os.fstat(fd)
                if not self._main_stat_is_safe(final_info):
                    raise _base.PlaybackUnavailableError(
                        "Playback owner session store must be private to the local operator"
                    )
                self._identity = (final_info.st_dev, final_info.st_ino)
            except _PendingInitialization:
                self._rollback_quietly(db)
                raise
            except _base.PlaybackError:
                self._rollback_quietly(db)
                raise
            except (sqlite3.Error, OSError, ValueError, TypeError, KeyError, OverflowError):
                self._rollback_quietly(db)
                raise _base.PlaybackUnavailableError(
                    "Playback owner session store is unavailable"
                ) from None
            except Exception:
                self._rollback_quietly(db)
                raise _base.PlaybackUnavailableError(
                    "Playback owner session store is unavailable"
                ) from None
        finally:
            self._close_db(db)
            try:
                os.close(fd)
            except OSError:
                pass

    def _read_meta(
        self,
        db: sqlite3.Connection,
        *,
        allow_other_boot: bool = False,
    ) -> tuple[int, str]:
        rows = db.execute(
            "SELECT singleton, schema_version, generation, boot_epoch "
            "FROM playback_owner_meta"
        ).fetchall()
        if len(rows) != 1:
            raise _malformed()
        singleton, version, generation, boot_epoch = rows[0]
        if _is_int(singleton) is False or singleton != 1:
            raise _malformed()
        if _is_int(version) is False or version != SCHEMA_VERSION:
            raise _malformed()
        if (
            _is_int(generation) is False
            or not 0 <= generation <= _base.MAX_SEQUENCE
        ):
            raise _malformed()
        boot = _boot_epoch_value(boot_epoch)
        if not allow_other_boot and boot != self._boot_epoch:
            raise _base.PlaybackUnavailableError(
                "Playback owner session store boot identity changed"
            )
        max_generation = db.execute(
            "SELECT MAX(generation) FROM playback_owner_sessions"
        ).fetchone()[0]
        if max_generation is not None:
            if (
                _is_int(max_generation) is False
                or not 1 <= max_generation <= _base.MAX_SEQUENCE
                or max_generation > generation
            ):
                raise _malformed()
        return generation, boot

    def _parse_session_row(self, row: tuple[Any, ...]) -> tuple[Any, str]:
        if type(row) is not tuple or len(row) != len(_SESSION_COLUMNS):
            raise _malformed()
        (
            session_id,
            generation,
            token_digest,
            principal_scope,
            principal_user_id,
            owner_id,
            encoder_id,
            destination_id,
            offer_id,
            grant_id,
            offer_binding_text,
            state,
            last_sequence,
            position_ms,
            active,
            expired,
            invalidated,
            boot_epoch,
            created_at,
            updated_at,
            expires_at,
        ) = row
        try:
            session_id = _base.validate_identifier(session_id, "session_id")
            principal_scope = _base.validate_identifier(
                principal_scope, "principal_scope",
            )
            principal_user_id = _base.validate_identifier(
                principal_user_id, "principal_user_id",
            )
            owner_id = _base.validate_identifier(owner_id, "owner_id")
            encoder_id = _base.validate_identifier(encoder_id, "encoder_id")
            destination_id = _base.validate_identifier(
                destination_id, "destination_id",
            )
            offer_id = _base.validate_identifier(offer_id, "offer_id")
        except _base.PlaybackError:
            raise _malformed() from None
        if (
            _is_int(generation) is False
            or not 1 <= generation <= _base.MAX_SEQUENCE
        ):
            raise _malformed()
        if type(token_digest) is not bytes or len(token_digest) != 32:
            raise _malformed()
        if grant_id is not None and (
            type(grant_id) is not str
            or not grant_id
            or len(grant_id) > _base.MAX_IDENTIFIER_LENGTH
        ):
            raise _malformed()
        binding = _decode_offer_binding(offer_binding_text, offer_id)
        if type(state) is not str or state not in _ALLOWED_STATES:
            raise _malformed()
        if last_sequence is not None and (
            _is_int(last_sequence) is False
            or not 1 <= last_sequence <= _base.MAX_SEQUENCE
        ):
            raise _malformed()
        if (
            _is_int(position_ms) is False
            or not 0 <= position_ms <= _base.MAX_POSITION_MS
        ):
            raise _malformed()
        flags: list[int] = []
        for flag in (active, expired, invalidated):
            if _is_int(flag) is False or flag not in (0, 1):
                raise _malformed()
            flags.append(flag)
        active_int, expired_int, invalidated_int = flags
        if active_int and state in _base.TERMINAL_EVENTS:
            raise _malformed()
        if active_int and (expired_int or invalidated_int):
            raise _malformed()
        boot = _boot_epoch_value(boot_epoch)
        created_at = _finite_number(created_at)
        updated_at = _finite_number(updated_at)
        expires_at = _finite_number(expires_at)
        lease = _base._PlaybackLease(
            session_id=session_id,
            generation=generation,
            token_digest=token_digest,
            principal_scope=principal_scope,
            principal_user_id=principal_user_id,
            owner_key=(principal_scope, principal_user_id, owner_id),
            offer_id=offer_id,
            offer=None,
            offer_binding=binding,
            grant_id=grant_id,
            owner_id=owner_id,
            encoder_id=encoder_id,
            destination_id=destination_id,
            state=state,
            last_sequence=last_sequence,
            position_ms=position_ms,
            active=bool(active_int),
            expired=bool(expired_int),
            invalidated=bool(invalidated_int),
            created_at=created_at,
            updated_at=updated_at,
            expires_at=expires_at,
        )
        return lease, boot

    def _load_session(
        self,
        db: sqlite3.Connection,
        session_id: str,
    ) -> tuple[Any, str] | None:
        row = db.execute(
            f"SELECT {_SESSION_SELECT} FROM playback_owner_sessions "
            "WHERE session_id=?",
            (session_id,),
        ).fetchone()
        if row is None:
            return None
        return self._parse_session_row(row)

    def _expire_all(self, db: sqlite3.Connection, now: float) -> None:
        db.execute(
            """
            UPDATE playback_owner_sessions
            SET expired=1, active=0
            WHERE expired=0
              AND (expires_at <= ? OR boot_epoch != ?)
            """,
            (now, self._boot_epoch),
        )

    def _ensure_capacity(self, db: sqlite3.Connection, count: int) -> None:
        if count < self.max_sessions:
            return
        rows = db.execute(
            f"SELECT {_SESSION_SELECT} FROM playback_owner_sessions "
            "WHERE active=0"
        ).fetchall()
        inactive = []
        for row in rows:
            lease, _boot = self._parse_session_row(row)
            if lease.active:
                raise _malformed()
            inactive.append(lease)
        inactive.sort(
            key=lambda lease: (
                lease.updated_at, lease.created_at, lease.session_id,
            )
        )
        needed = count - self.max_sessions + 1
        if len(inactive) < needed:
            raise _base.PlaybackUnavailableError(
                "Playback session capacity is exhausted"
            )
        for lease in inactive[:needed]:
            cursor = db.execute(
                "DELETE FROM playback_owner_sessions "
                "WHERE session_id=? AND active=0",
                (lease.session_id,),
            )
            if cursor.rowcount != 1:
                raise _base.PlaybackUnavailableError(
                    "Playback session store is unavailable"
                )

    def _new_session_id(self, db: sqlite3.Connection) -> str:
        while True:
            candidate = secrets.token_urlsafe(24)
            exists = db.execute(
                "SELECT 1 FROM playback_owner_sessions WHERE session_id=?",
                (candidate,),
            ).fetchone()
            if exists is None:
                return candidate

    def _now(self) -> float:
        return _base._registry_now(self.clock)

    # ------------------------------------------------------------------
    # Public protocol (same interface as PlaybackOwnerRegistry)
    # ------------------------------------------------------------------
    def open_session(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        offer_id: str,
        owner_id: str,
        encoder_id: str,
        destination_id: str,
        offer: Any = None,
        grant_id: str | None = None,
        offer_binding: Any = None,
    ) -> OpenedPlaybackSession:
        scope = _base.validate_identifier(principal_scope, "principal_scope")
        user = _base.validate_identifier(principal_user_id, "principal_user_id")
        offer_id = _base.validate_identifier(offer_id, "offer_id")
        owner = _base.validate_identifier(owner_id, "owner_id")
        encoder = _base.validate_identifier(encoder_id, "encoder_id")
        destination = _base.validate_identifier(
            destination_id, "destination_id",
        )
        if grant_id is not None and (
            type(grant_id) is not str
            or not grant_id
            or len(grant_id) > _base.MAX_IDENTIFIER_LENGTH
        ):
            raise _base.PlaybackValidationError("grant identity is invalid")
        binding = _base._offer_binding(offer_id, offer, offer_binding)
        binding_text = _encode_offer_binding(binding)

        with self._transaction() as db:
            now = self._now()
            generation_before, _meta_boot = self._read_meta(db)
            self._expire_all(db, now)
            active_rows = db.execute(
                f"SELECT {_SESSION_SELECT} FROM playback_owner_sessions "
                "WHERE principal_scope=? AND principal_user_id=? "
                "AND owner_id=? AND active=1",
                (scope, user, owner),
            ).fetchall()
            if len(active_rows) > 1:
                raise _malformed()
            if active_rows:
                active_lease, _active_boot = self._parse_session_row(
                    active_rows[0],
                )
                if (
                    active_lease.active
                    and not active_lease.expired
                    and not active_lease.invalidated
                    and active_lease.expires_at > now
                ):
                    raise _base.PlaybackConflictError(
                        "Playback owner already has an active writer"
                    )
                cursor = db.execute(
                    "UPDATE playback_owner_sessions SET active=0 "
                    "WHERE session_id=? AND active=1",
                    (active_lease.session_id,),
                )
                if cursor.rowcount != 1:
                    raise _base.PlaybackUnavailableError(
                        "Playback owner session store is unavailable"
                    )

            count = db.execute(
                "SELECT COUNT(*) FROM playback_owner_sessions"
            ).fetchone()[0]
            if _is_int(count) is False or count < 0:
                raise _malformed()
            self._ensure_capacity(db, count)

            # A replacement writer fences every earlier session for this exact
            # viewer+owner so stale reads/callbacks cannot observe it as live.
            db.execute(
                "UPDATE playback_owner_sessions "
                "SET active=0, invalidated=1 "
                "WHERE principal_scope=? AND principal_user_id=? AND owner_id=?",
                (scope, user, owner),
            )

            generation = generation_before + 1
            if generation > _base.MAX_SEQUENCE:
                raise _base.PlaybackUnavailableError(
                    "Playback generation is exhausted"
                )
            session_id = self._new_session_id(db)
            lease_token = secrets.token_urlsafe(32)
            token_digest = _base._token_digest(lease_token)
            db.execute(
                """
                INSERT INTO playback_owner_sessions(
                    session_id, generation, token_digest, principal_scope,
                    principal_user_id, owner_id, encoder_id, destination_id,
                    offer_id, grant_id, offer_binding, state, last_sequence,
                    position_ms, active, expired, invalidated, boot_epoch,
                    created_at, updated_at, expires_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    session_id,
                    generation,
                    token_digest,
                    scope,
                    user,
                    owner,
                    encoder,
                    destination,
                    offer_id,
                    grant_id,
                    binding_text,
                    _base.INITIAL_STATE,
                    None,
                    0,
                    1,
                    0,
                    0,
                    self._boot_epoch,
                    now,
                    now,
                    now + self.ttl_seconds,
                ),
            )
            cursor = db.execute(
                "UPDATE playback_owner_meta SET generation=? "
                "WHERE singleton=1 AND generation=?",
                (generation, generation_before),
            )
            if cursor.rowcount != 1:
                raise _base.PlaybackUnavailableError(
                    "Playback owner session store is unavailable"
                )
            return OpenedPlaybackSession(
                session_id=session_id,
                generation=generation,
                lease_token=lease_token,
            )

    def lookup_binding(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        session_id: str,
    ) -> PlaybackSessionBinding:
        scope = _base.validate_identifier(principal_scope, "principal_scope")
        user = _base.validate_identifier(principal_user_id, "principal_user_id")
        sid = _base.validate_identifier(session_id, "session_id")
        with self._transaction() as db:
            self._read_meta(db)
            loaded = self._load_session(db, sid)
            if loaded is None:
                raise _base.PlaybackNotFoundError()
            lease, _boot = loaded
            if (
                lease.principal_scope != scope
                or lease.principal_user_id != user
            ):
                raise _base.PlaybackNotFoundError()
            return _base._lease_binding(lease)

    def active_owner_binding(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        owner_id: str,
    ) -> PlaybackSessionBinding | None:
        scope = _base.validate_identifier(principal_scope, "principal_scope")
        user = _base.validate_identifier(principal_user_id, "principal_user_id")
        owner = _base.validate_identifier(owner_id, "owner_id")
        with self._transaction() as db:
            now = self._now()
            self._read_meta(db)
            self._expire_all(db, now)
            rows = db.execute(
                f"SELECT {_SESSION_SELECT} FROM playback_owner_sessions "
                "WHERE principal_scope=? AND principal_user_id=? "
                "AND owner_id=? AND active=1",
                (scope, user, owner),
            ).fetchall()
            if len(rows) > 1:
                raise _malformed()
            if not rows:
                return None
            lease, _boot = self._parse_session_row(rows[0])
            if (
                not lease.active
                or lease.expired
                or lease.invalidated
                or lease.expires_at <= now
            ):
                if lease.active:
                    db.execute(
                        "UPDATE playback_owner_sessions SET active=0 "
                        "WHERE session_id=? AND active=1",
                        (lease.session_id,),
                    )
                return None
            return _base._lease_binding(lease)

    def invalidate_session(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        session_id: str,
        generation: int | None = None,
        lease_token: str | None = None,
    ) -> bool:
        scope = _base.validate_identifier(principal_scope, "principal_scope")
        user = _base.validate_identifier(principal_user_id, "principal_user_id")
        sid = _base.validate_identifier(session_id, "session_id")
        if generation is not None:
            generation = _base.validate_generation(generation)
        token = (
            _base.validate_lease_token(lease_token)
            if lease_token is not None
            else None
        )
        with self._transaction() as db:
            now = self._now()
            self._read_meta(db)
            self._expire_all(db, now)
            loaded = self._load_session(db, sid)
            if loaded is None:
                return False
            lease, _boot = loaded
            if (
                lease.principal_scope != scope
                or lease.principal_user_id != user
            ):
                return False
            if generation is not None and lease.generation != generation:
                return False
            if token is not None and not _base._verify_lease_token(lease, token):
                return False
            where = (
                "session_id=? AND principal_scope=? AND principal_user_id=? "
                "AND generation=?"
            )
            params: list[Any] = [
                lease.session_id,
                lease.principal_scope,
                lease.principal_user_id,
                lease.generation,
            ]
            if token is not None:
                where += " AND token_digest=?"
                params.append(lease.token_digest)
            cursor = db.execute(
                "UPDATE playback_owner_sessions "
                "SET active=0, invalidated=1 "
                f"WHERE {where}",
                params,
            )
            if cursor.rowcount != 1:
                return False
            return True

    def record_event(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        session_id: str,
        generation: int,
        lease_token: str,
        sequence: int,
        event: str,
        position_ms: int,
    ) -> PlaybackObservedState:
        scope = _base.validate_identifier(principal_scope, "principal_scope")
        user = _base.validate_identifier(principal_user_id, "principal_user_id")
        sid = _base.validate_identifier(session_id, "session_id")
        generation = _base.validate_generation(generation)
        token = _base.validate_lease_token(lease_token)
        sequence = _base.validate_sequence(sequence)
        event = _base.validate_event(event)
        position_ms = _base.validate_position_ms(position_ms)

        with self._transaction() as db:
            now = self._now()
            self._read_meta(db)
            self._expire_all(db, now)
            loaded = self._load_session(db, sid)
            if loaded is None:
                raise _base.PlaybackNotFoundError()
            lease, _boot = loaded
            if (
                lease.principal_scope != scope
                or lease.principal_user_id != user
            ):
                raise _base.PlaybackNotFoundError()
            if not _base._verify_lease_token(lease, token):
                raise _base.PlaybackForbiddenError("Playback lease is invalid")
            if generation != lease.generation:
                raise _base.PlaybackConflictError(
                    "Playback session generation is stale"
                )
            if lease.expired:
                raise _base.PlaybackConflictError("Playback lease has expired")
            if not lease.active:
                raise _base.PlaybackConflictError(
                    "Playback session is no longer active"
                )
            previous_sequence = lease.last_sequence
            _base._apply_playback_event(
                lease,
                event=event,
                sequence=sequence,
                position_ms=position_ms,
                now=now,
                ttl_seconds=self.ttl_seconds,
            )
            cursor = db.execute(
                """
                UPDATE playback_owner_sessions
                SET last_sequence=?, updated_at=?, expires_at=?,
                    position_ms=?, state=?, active=?
                WHERE session_id=? AND principal_scope=?
                  AND principal_user_id=? AND generation=?
                  AND token_digest=?
                  AND active=1 AND expired=0 AND invalidated=0
                  AND last_sequence IS ?
                """,
                (
                    lease.last_sequence,
                    lease.updated_at,
                    lease.expires_at,
                    lease.position_ms,
                    lease.state,
                    1 if lease.active else 0,
                    lease.session_id,
                    lease.principal_scope,
                    lease.principal_user_id,
                    lease.generation,
                    lease.token_digest,
                    previous_sequence,
                ),
            )
            if cursor.rowcount != 1:
                raise _base.PlaybackConflictError(
                    "Playback session is no longer active"
                )
            return _base._lease_snapshot(lease)

    def read_session(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        session_id: str,
    ) -> PlaybackObservedState:
        scope = _base.validate_identifier(principal_scope, "principal_scope")
        user = _base.validate_identifier(principal_user_id, "principal_user_id")
        sid = _base.validate_identifier(session_id, "session_id")
        with self._transaction() as db:
            now = self._now()
            self._read_meta(db)
            self._expire_all(db, now)
            loaded = self._load_session(db, sid)
            if loaded is None:
                raise _base.PlaybackNotFoundError()
            lease, _boot = loaded
            if (
                lease.principal_scope != scope
                or lease.principal_user_id != user
            ):
                raise _base.PlaybackNotFoundError()
            if lease.expired:
                raise _base.PlaybackConflictError(
                    "Playback session has expired"
                )
            if lease.invalidated:
                raise _base.PlaybackConflictError(
                    "Playback session is no longer active"
                )
            return _base._lease_snapshot(lease)


PlaybackSessionRegistry = SqlitePlaybackOwnerRegistry

__all__ = [
    "SqlitePlaybackOwnerRegistry",
    "PlaybackSessionRegistry",
    "SCHEMA_VERSION",
    "BOOT_ID_PATH",
]
