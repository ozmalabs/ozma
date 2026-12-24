#!/usr/bin/env python3
"""Operate an isolated, authenticated local Ozma media service.

This is a thin operator wrapper around the existing Python controller and
media tools.  It never edits the controller or API and refuses well-known live
Ozma state paths.  Every mutable path, credential and listener is explicit so
a disposable local service can be created and exercised without touching a
running controller or a production deployment.
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import errno
import fcntl
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import socket
import stat
import subprocess
import sys
import time
from typing import Any, Callable, Mapping

import httpx

REPO_ROOT = Path(__file__).resolve().parents[1]
CONTROLLER_DIR = REPO_ROOT / "controller"
for _search_path in (str(CONTROLLER_DIR), str(REPO_ROOT)):
    if _search_path not in sys.path:
        sys.path.insert(0, _search_path)

from controller.jellyfin_auth import jellyfin_authorization_header
from controller.jellyfin_catalog import JellyfinCatalogAdapter
from controller.key_at_rest import write_private_file
from controller.media_catalog_runtime import configured_runtime
from controller.media_delivery import configured_source_roots
from controller.media_hls import configured_hls_root, configured_hls_video_encoder
from controller.media_index import CatalogError, MediaIndex
from controller.media_playback_config import (
    PLAYBACK_DB_ENV,
    PlaybackDatabaseConfigError,
    sqlite_path_family,
    validate_playback_database_path,
)
from controller.routing.ffmpeg_provider import discover_ffmpeg_build
from controller.users import UserManager


SERVICE_ROOT_ENV = "OZMA_MEDIA_SERVICE_ROOT"
TICKET_KEY_ENV = "OZMA_MEDIA_TICKET_KEY_FILE"
PREVIOUS_TICKET_KEY_ENV = "OZMA_MEDIA_TICKET_PREVIOUS_PUBLIC_KEY_FILE"
LOGIN_USERNAME_ENV = "OZMA_MEDIA_SERVICE_LOGIN_USERNAME"
LOGIN_PASSWORD_ENV = "OZMA_MEDIA_SERVICE_LOGIN_PASSWORD"
DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 17480
DEFAULT_SCOPE = "local/media"
DEFAULT_USERNAME = "media-owner"
DEFAULT_ENCODER = "libx264"
SERVICE_DIRECTORIES = (
    "media", "state", "hls", "backups", "logs", "run", "home", "tmp",
    "home/.config", "home/.cache", "home/.local/state", "home/.local/share",
)
REQUIRED_MEDIA_ENV = (
    "OZMA_MEDIA_INDEX_PATH", "OZMA_MEDIA_PRINCIPAL_SCOPE",
    "OZMA_MEDIA_PRINCIPAL_USER_ID",
)
JELLYFIN_ENV = ("OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY", "OZMA_JELLYFIN_USER_ID")
HLS_MIN_FREE_BYTES = 512 * 1024 * 1024


class ServiceError(RuntimeError):
    """A safe local media service operation could not be completed."""


def _utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _has_control_or_surrounding_space(value: str) -> bool:
    return bool(
        not value
        or value != value.strip()
        or any(ord(char) < 32 or ord(char) == 127 for char in value)
    )


def _lexical_abs(value: str | Path, label: str) -> Path:
    text = str(value)
    if _has_control_or_surrounding_space(text):
        raise ServiceError(f"{label} contains unsafe control characters or surrounding whitespace.")
    path = Path(os.path.expanduser(text))
    if not path.is_absolute():
        raise ServiceError(f"{label} must be an absolute path.")
    return Path(os.path.normpath(str(path)))


def _validate_env_value(key: str, value: str, label: str) -> None:
    if _has_control_or_surrounding_space(value):
        raise ServiceError(f"{label} has an unsafe value for {key}.")
    if value[0] in {"'", '"'} or value[-1] in {"'", '"'}:
        raise ServiceError(
            f"{label} must use unquoted KEY=VALUE syntax for {key}; quotes are not allowed."
        )


def _validate_password_value(password: str, label: str) -> None:
    if (
        not isinstance(password, str)
        or not 8 <= len(password) <= 256
        or any(char.isspace() or char in {'"', "'", "\\"} for char in password)
        or any(ord(char) < 32 or ord(char) == 127 for char in password)
    ):
        raise ServiceError(
            f"{label} must be 8-256 printable characters without whitespace, quotes, or backslashes."
        )


def _secret_from_bytes(raw: bytes, label: str) -> str:
    if len(raw) > 4096:
        raise ServiceError(f"{label} secret is too large.")
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ServiceError(f"{label} secret must be UTF-8.") from exc
    if text.endswith("\r\n"):
        text = text[:-2]
    elif text.endswith("\n"):
        text = text[:-1]
    if _has_control_or_surrounding_space(text) or "\n" in text or "\r" in text:
        raise ServiceError(f"{label} secret contains unsafe characters.")
    return text


def _read_secret_file(path_value: str | Path, label: str) -> str:
    path = _lexical_abs(path_value, label)
    _reject_live_path(path, f"{label} secret file")
    try:
        info = path.lstat()
    except OSError as exc:
        raise ServiceError(f"{label} secret file is unavailable.") from exc
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise ServiceError(f"{label} secret file must be a regular, non-symlink file.")
    if stat.S_IMODE(info.st_mode) & 0o077:
        raise ServiceError(f"{label} secret file must be private (mode 0600).")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags)
    except OSError as exc:
        raise ServiceError(f"{label} secret file is unavailable.") from exc
    try:
        opened = os.fstat(fd)
        if not stat.S_ISREG(opened.st_mode) or stat.S_IMODE(opened.st_mode) & 0o077:
            raise ServiceError(f"{label} secret file must be a private regular file.")
        raw = os.read(fd, 4097)
    finally:
        os.close(fd)
    return _secret_from_bytes(raw, label)


def _read_secret_stdin(label: str) -> str:
    raw = sys.stdin.buffer.read(4097)
    return _secret_from_bytes(raw, label)


def _forbidden_live_roots() -> tuple[Path, ...]:
    roots = [
        Path("/etc/ozma"),
        Path("/var/lib/ozma"),
        Path("/var/lib/ozma-node"),
        Path("/run/ozma"),
        Path("/run/ozma-node"),
        Path.home() / ".config" / "ozma",
        REPO_ROOT / "controller",
    ]
    checked = []
    for root in roots:
        try:
            checked.append(root.resolve(strict=False))
        except OSError:
            checked.append(root)
    return tuple(roots + checked)


def _reject_live_path(path: Path, label: str) -> None:
    candidates = [path]
    try:
        candidates.append(path.resolve(strict=False))
    except OSError:
        pass
    for candidate in candidates:
        for forbidden in _forbidden_live_roots():
            if candidate == forbidden or forbidden in candidate.parents:
                raise ServiceError(
                    f"{label} must not use the existing live Ozma path {forbidden}."
                )


def _private_dir_check(path: Path) -> tuple[bool, str]:
    try:
        info = path.lstat()
    except OSError:
        return False, f"{path} is unavailable"
    if stat.S_ISLNK(info.st_mode):
        return False, f"{path} is a symlink"
    if not stat.S_ISDIR(info.st_mode):
        return False, f"{path} is not a directory"
    mode = stat.S_IMODE(info.st_mode)
    if mode & 0o077:
        return False, f"{path} has unsafe mode {mode:04o}; require 0700"
    if mode & 0o700 != 0o700:
        return False, f"{path} is not owner-readable/writable/searchable ({mode:04o})"
    return True, f"{path} is private ({mode:04o})"


def _private_file_check(path: Path) -> tuple[bool, str]:
    try:
        info = path.lstat()
    except OSError:
        return False, f"{path} is unavailable"
    if stat.S_ISLNK(info.st_mode):
        return False, f"{path} is a symlink"
    if not stat.S_ISREG(info.st_mode):
        return False, f"{path} is not a regular file"
    mode = stat.S_IMODE(info.st_mode)
    if mode & 0o077:
        return False, f"{path} has unsafe mode {mode:04o}; require 0600"
    return True, f"{path} is private ({mode:04o})"


def _ensure_dir(path: Path, *, tighten: bool = True) -> None:
    if not path.exists() and not path.is_symlink():
        os.makedirs(path, mode=0o700, exist_ok=True)
    try:
        info = path.lstat()
    except OSError as exc:
        raise ServiceError(f"Directory {path} is unavailable.") from exc
    if stat.S_ISLNK(info.st_mode):
        raise ServiceError(f"Directory {path} must not be a symlink.")
    if not stat.S_ISDIR(info.st_mode):
        raise ServiceError(f"{path} is not a directory.")
    if tighten:
        try:
            os.chmod(path, 0o700)
        except OSError as exc:
            raise ServiceError(f"Could not tighten {path} to 0700.") from exc


def _require_private_file(path: Path, label: str) -> None:
    ok, detail = _private_file_check(path)
    if not ok:
        raise ServiceError(f"{label}: {detail}")


def _paths_conflict(first: Path, second: Path) -> bool:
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


def _private_database_path(
    raw: str, label: str
) -> Path:
    path = _lexical_abs(raw, label)
    _reject_live_path(path, label)
    return path


def _check_playback_database_path(
    path: Path, env: Mapping[str, str]
) -> None:
    conflicts: list[tuple[str, Path]] = []
    for other_name, other_label in (
        ("OZMA_MEDIA_INDEX_PATH", "media index"),
        ("OZMA_JELLYFIN_COMPAT_DB", "Jellyfin compatibility database"),
    ):
        other_raw = env.get(other_name, "").strip()
        if not other_raw:
            continue
        try:
            other = _lexical_abs(other_raw, other_name)
        except ServiceError:
            continue
        conflicts.append((f"{other_name} ({other_label})", other))
    try:
        validate_playback_database_path(
            path,
            conflicts=conflicts,
            label="Shared playback database",
        )
    except PlaybackDatabaseConfigError as exc:
        raise ServiceError(str(exc)) from None


def _read_env_file(path: Path) -> dict[str, str]:
    try:
        info = path.lstat()
    except OSError as exc:
        raise ServiceError(f"Environment file {path} is unavailable.") from exc
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise ServiceError(f"Environment file {path} must be a regular, non-symlink file.")
    if info.st_size > 1024 * 1024:
        raise ServiceError(f"Environment file {path} is too large.")
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise ServiceError(f"Environment file {path} could not be read.") from exc
    entries: dict[str, str] = {}
    for line_number, raw in enumerate(text.splitlines(), start=1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("export "):
            line = line[7:].strip()
        if "=" not in line:
            raise ServiceError(
                f"Environment file {path} line {line_number} is not KEY=VALUE."
            )
        key, value = line.split("=", 1)
        if key != key.strip() or value != value.strip():
            raise ServiceError(
                f"Environment file {path} line {line_number} has surrounding whitespace."
            )
        if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key):
            raise ServiceError(
                f"Environment file {path} line {line_number} has an invalid key."
            )
        try:
            _validate_env_value(key, value, f"Environment file {path} line {line_number}")
        except ServiceError as exc:
            raise ServiceError(str(exc)) from exc
        entries[key] = value
    return entries


def _write_env_file(path: Path, lines: list[str]) -> None:
    parent = path.parent
    if not parent.exists():
        os.makedirs(parent, mode=0o700, exist_ok=True)
    try:
        info = parent.lstat()
    except OSError as exc:
        raise ServiceError(f"Environment file directory {parent} is unavailable.") from exc
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
        raise ServiceError(f"Environment file directory {parent} must be a real directory.")
    for line_number, line in enumerate(lines, start=1):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if "=" not in stripped:
            raise ServiceError(f"Generated environment line {line_number} is not KEY=VALUE.")
        key, value = stripped.split("=", 1)
        if key != key.strip() or value != value.strip():
            raise ServiceError(f"Generated environment line {line_number} has surrounding whitespace.")
        if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key):
            raise ServiceError(f"Generated environment line {line_number} has an invalid key.")
        _validate_env_value(key, value, f"Generated environment line {line_number}")
    write_private_file(path, ("\n".join(lines) + "\n").encode("utf-8"))


def _truthy(value: str | None) -> bool:
    return (value or "").strip().lower() in {"1", "true", "yes", "on"}


def _loopback_host(host: str) -> bool:
    return host.strip().lower() in {"127.0.0.1", "localhost", "::1"}


def _origin(host: str, port: int) -> str:
    bind = host.strip()
    if bind in {"0.0.0.0", ""}:
        bind = "127.0.0.1"
    if ":" in bind and not bind.startswith("["):
        bind = f"[{bind}]"
    return f"http://{bind}:{port}"


def _check(checks: list[dict[str, Any]], name: str, ok: bool, detail: str) -> None:
    checks.append({"name": name, "ok": bool(ok), "detail": detail})


def _service_paths(root: Path) -> dict[str, Path]:
    return {
        "root": root,
        "media": root / "media",
        "state": root / "state",
        "hls": root / "hls",
        "backups": root / "backups",
        "logs": root / "logs",
        "run": root / "run",
        "home": root / "home",
        "tmp": root / "tmp",
        "env": root / "media.env",
        "pid": root / "run" / "controller.pid",
        "log": root / "logs" / "controller.log",
    }


def _service_owner_busy_error(root_path: Path) -> ServiceError:
    return ServiceError(
        f"Service root {root_path} is already running and owned by another local media "
        "service owner (single-owner lock is held)."
    )


def _verify_private_lock_directory_fd(
    fd: int, path: Path, *, label: str, lock_name: str,
) -> None:
    try:
        info = os.fstat(fd)
    except OSError:
        raise ServiceError(
            f"{label} {path} could not be verified for the {lock_name}."
        ) from None
    if not stat.S_ISDIR(info.st_mode):
        raise ServiceError(f"{label} {path} is not a directory.")
    if info.st_uid != os.geteuid():
        raise ServiceError(
            f"{label} {path} is not owned by the current service account."
        )
    mode = stat.S_IMODE(info.st_mode)
    if mode & 0o077:
        raise ServiceError(
            f"{label} {path} is not private (mode {mode:04o}; require 0700)."
        )
    if mode & 0o700 != 0o700:
        raise ServiceError(
            f"{label} {path} is not owner-readable/writable/searchable ({mode:04o})."
        )
    try:
        path_info = path.lstat()
    except OSError:
        raise ServiceError(f"{label} {path} is unavailable.") from None
    if stat.S_ISLNK(path_info.st_mode) or not stat.S_ISDIR(path_info.st_mode):
        raise ServiceError(f"{label} {path} must be a real directory.")
    if (path_info.st_dev, path_info.st_ino) != (info.st_dev, info.st_ino):
        raise ServiceError(
            f"{label} {path} changed while acquiring the {lock_name}."
        )


def _verify_private_service_root_fd(fd: int, root_path: Path) -> None:
    _verify_private_lock_directory_fd(
        fd, root_path, label="Service root", lock_name="single-owner lock",
    )


def _open_private_lock_directory_fd(
    path: Path,
    *,
    label: str,
    lock_name: str,
    reject_live_label: str | None = None,
) -> int:
    if path == Path("/"):
        raise ServiceError(f"{label} must not be /.")
    if reject_live_label is not None:
        _reject_live_path(path, reject_live_label)
    for name in ("O_DIRECTORY", "O_NOFOLLOW", "O_CLOEXEC"):
        if not hasattr(os, name):
            raise ServiceError(
                "Local media service locking requires Linux directory flags "
                f"({name} is unavailable)."
            )
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    try:
        path_info = path.lstat()
    except OSError:
        path_info = None
    if path_info is not None and stat.S_ISLNK(path_info.st_mode):
        raise ServiceError(
            f"{label} {path} must be a real directory (symlinks are not allowed)."
        )
    try:
        fd = os.open(path, flags)
    except OSError as exc:
        if exc.errno == errno.ELOOP:
            raise ServiceError(
                f"{label} {path} must be a real directory (symlinks are not allowed)."
            ) from None
        reason = exc.strerror or type(exc).__name__
        raise ServiceError(
            f"{label} {path} is unavailable for the {lock_name}: {reason}."
        ) from None
    try:
        _verify_private_lock_directory_fd(
            fd, path, label=label, lock_name=lock_name,
        )
    except BaseException:
        os.close(fd)
        raise
    return fd


def _open_private_service_root_fd(root_path: Path) -> int:
    return _open_private_lock_directory_fd(
        root_path,
        label="Service root",
        lock_name="single-owner lock",
        reject_live_label="service root",
    )


def _acquire_private_directory_lock(
    path: Path,
    *,
    label: str,
    lock_name: str,
    timeout: float | None = None,
    reject_live_label: str | None = None,
    busy_error: Callable[[], ServiceError] | None = None,
) -> int:
    fd = _open_private_lock_directory_fd(
        path,
        label=label,
        lock_name=lock_name,
        reject_live_label=reject_live_label,
    )
    try:
        deadline = None if timeout is None else time.monotonic() + max(0.0, timeout)
        while True:
            locked_out = False
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except InterruptedError:
                continue
            except BlockingIOError:
                locked_out = True
            except OSError as exc:
                if exc.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                    locked_out = True
                else:
                    reason = exc.strerror or type(exc).__name__
                    raise ServiceError(
                        f"Could not acquire the {lock_name} for {path}: {reason}."
                    ) from None
            if locked_out:
                if deadline is None:
                    if busy_error is not None:
                        raise busy_error() from None
                    raise ServiceError(
                        f"{label} {path} is already locked for the {lock_name}."
                    ) from None
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise ServiceError(
                        f"Timed out after {max(0.0, timeout):g}s waiting for the {lock_name} "
                        f"on {path}; another local media service operation is still running."
                    ) from None
                time.sleep(min(0.05, remaining))
        _verify_private_lock_directory_fd(
            fd, path, label=label, lock_name=lock_name,
        )
    except BaseException:
        try:
            fcntl.flock(fd, fcntl.LOCK_UN)
        except OSError:
            pass
        os.close(fd)
        raise
    return fd


def _acquire_service_owner_lock(root_path: Path) -> int:
    return _acquire_private_directory_lock(
        root_path,
        label="Service root",
        lock_name="single-owner lock",
        reject_live_label="service root",
        busy_error=lambda: _service_owner_busy_error(root_path),
    )


def _acquire_service_operation_lock(root_path: Path, *, timeout: float) -> int:
    return _acquire_private_directory_lock(
        root_path / "state",
        label="Service state directory",
        lock_name="operation lock",
        timeout=timeout,
    )


def _release_service_owner_lock(fd: int) -> None:
    try:
        fcntl.flock(fd, fcntl.LOCK_UN)
    except OSError:
        pass
    finally:
        os.close(fd)


@contextmanager
def _service_owner_lock(root_path: Path) -> Any:
    fd = _acquire_service_owner_lock(root_path)
    try:
        yield fd
    finally:
        _release_service_owner_lock(fd)


@contextmanager
def _service_operation_lock(root_path: Path, *, timeout: float) -> Any:
    fd = _acquire_service_operation_lock(root_path, timeout=timeout)
    try:
        yield fd
    finally:
        _release_service_owner_lock(fd)


@contextmanager
def _service_start_lock(root_path: Path, *, timeout: float = 45.0) -> Any:
    with _service_operation_lock(root_path, timeout=timeout) as fd:
        yield fd


def _check_service_owner_lock_available(root_path: Path) -> None:
    fd = _acquire_service_owner_lock(root_path)
    _release_service_owner_lock(fd)


def _load_service(
    root: str | Path | None,
    env_file: str | Path | None,
    *,
    require_private: bool = True,
) -> tuple[Path, Path, dict[str, str]]:
    given_root = _lexical_abs(root, "--root") if root is not None else None
    env_path = _lexical_abs(env_file, "--env-file") if env_file is not None else None
    if env_path is None:
        if given_root is None:
            raise ServiceError("--root or --env-file is required.")
        env_path = given_root / "media.env"
    if not env_path.exists():
        raise ServiceError(f"Service environment file does not exist: {env_path}")
    if require_private:
        _require_private_file(env_path, "Environment file")
    env = _read_env_file(env_path)
    env_root_value = env.get(SERVICE_ROOT_ENV, "").strip()
    if given_root is None:
        if not env_root_value:
            raise ServiceError(f"{SERVICE_ROOT_ENV} is missing from {env_path}.")
        root_path = _lexical_abs(env_root_value, SERVICE_ROOT_ENV)
    else:
        root_path = given_root
        if env_root_value:
            declared = _lexical_abs(env_root_value, SERVICE_ROOT_ENV)
            if declared != root_path:
                raise ServiceError(
                    f"{SERVICE_ROOT_ENV} in {env_path} does not match --root."
                )
    _reject_live_path(root_path, "service root")
    _reject_live_path(env_path, "environment file")
    return root_path, env_path, env


def _safe_config(root: Path, env_file: Path, env: Mapping[str, str]) -> dict[str, Any]:
    source_roots: list[str] = []
    raw_roots = env.get("OZMA_MEDIA_SOURCE_ROOTS", "").strip()
    if raw_roots:
        try:
            parsed = json.loads(raw_roots)
            if isinstance(parsed, list):
                source_roots = [str(item) for item in parsed if isinstance(item, str)]
        except json.JSONDecodeError:
            source_roots = []
    encoder = env.get("OZMA_MEDIA_HLS_VIDEO_ENCODER", "")
    gpu_index = env.get("OZMA_MEDIA_HLS_GPU_INDEX", "")
    return {
        "root": str(root),
        "env_file": str(env_file),
        "api_host": env.get("OZMA_API_HOST", ""),
        "api_port": env.get("OZMA_API_PORT", ""),
        "auth_enabled": _truthy(env.get("OZMA_AUTH")),
        "media_ticket_key_configured": bool(env.get(TICKET_KEY_ENV)),
        "media_ticket_previous_public_key_configured": bool(env.get(PREVIOUS_TICKET_KEY_ENV)),
        "login_username": env.get(LOGIN_USERNAME_ENV, ""),
        "principal_scope": env.get("OZMA_MEDIA_PRINCIPAL_SCOPE", ""),
        "principal_user_id": env.get("OZMA_MEDIA_PRINCIPAL_USER_ID", ""),
        "media_index_path": env.get("OZMA_MEDIA_INDEX_PATH", ""),
        "media_playback_db": env.get(PLAYBACK_DB_ENV, ""),
        "shared_playback_enabled": bool(env.get(PLAYBACK_DB_ENV, "").strip()),
        "media_source_roots": source_roots,
        "hls_root": env.get("OZMA_MEDIA_HLS_ROOT", ""),
        "hls_video_encoder": encoder,
        "hls_gpu_index": int(gpu_index) if encoder == "h264_nvenc" and gpu_index.isdigit() else None,
        "jellyfin_configured": all(env.get(name, "").strip() for name in JELLYFIN_ENV),
        "jellyfin_compat_enabled": _truthy(env.get("OZMA_JELLYFIN_COMPAT")),
        "ffmpeg": shutil.which("ffmpeg") or "",
        "ffprobe": shutil.which("ffprobe") or "",
    }


def _ticket_key_path(name: str, root: Path, env: Mapping[str, str]) -> Path:
    path = _lexical_abs(env[name], name)
    if str(path) != env[name] or str(path).startswith("//"):
        raise ServiceError("noncanonical key path")
    _reject_live_path(path, name)
    if path.resolve(strict=False) != path or not _private_dir_check(path.parent)[0]:
        raise ServiceError("unsafe directory")
    paths = _service_paths(root)
    reserved_dirs = [paths[name] for name in ("run", "logs", "backups", "tmp", "home", "hls", "media")]
    reserved_dirs.extend(configured_source_roots(dict(env)))
    hls = configured_hls_root(dict(env))
    if hls is not None:
        reserved_dirs.append(hls)
    if any(directory.resolve() in path.parents for directory in reserved_dirs):
        raise ServiceError("reserved service directory")
    users = _lexical_abs(env["OZMA_USERS_PATH"], "users")
    reserved = [paths["env"], users, users.with_suffix(".json.lock"), users.with_suffix(".tmp"),
                paths["state"] / "scenarios.json", paths["state"] / "node_tokens.json"]
    for name in ("OZMA_JWT_KEY_FILE", "OZMA_CONTROLLER_MASTER_KEY_FILE", "OZMA_NODE_TOKEN_STORE"):
        if env.get(name):
            reserved.append(_lexical_abs(env[name], name))
    for name in ("OZMA_MEDIA_INDEX_PATH", PLAYBACK_DB_ENV, "OZMA_JELLYFIN_COMPAT_DB"):
        if env.get(name):
            reserved.extend(sqlite_path_family(_lexical_abs(env[name], name)))
    if any(_paths_conflict(path, other) for other in reserved):
        raise ServiceError("conflicting service files")
    return path


def _previous_ticket_public_key(root: Path, env: Mapping[str, str], current: Path) -> bytes:
    path = _ticket_key_path(PREVIOUS_TICKET_KEY_ENV, root, env)
    if _paths_conflict(path, current):
        raise ServiceError("conflicting ticket keys")
    _require_private_file(path, PREVIOUS_TICKET_KEY_ENV)
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size != 32
                or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) not in (0o400, 0o600)):
            raise ServiceError("unsafe previous public key file")
        return os.read(fd, 33)
    finally:
        os.close(fd)


def _media_ticket_keys(root: Path, env: Mapping[str, str], *, validate_only: bool = False):
    """Only startup may provision the signer. The previous key is read-only."""
    if TICKET_KEY_ENV not in env:
        if PREVIOUS_TICKET_KEY_ENV in env:
            raise ServiceError(f"{PREVIOUS_TICKET_KEY_ENV} requires {TICKET_KEY_ENV}.")
        return None, None
    from controller.auth import MediaTicketAuthority, load_jwt_keypair

    try:
        path = _ticket_key_path(TICKET_KEY_ENV, root, env)
        previous = None
        if PREVIOUS_TICKET_KEY_ENV in env:
            previous = _previous_ticket_public_key(root, env, path)
        master = _lexical_abs(env["OZMA_CONTROLLER_MASTER_KEY_FILE"], "master key")
        jwt = _lexical_abs(env["OZMA_JWT_KEY_FILE"], "JWT key")
        _reject_live_path(master, "master key")
        _reject_live_path(jwt, "JWT key")
        _require_private_file(master, "master key")
        existing_key = os.path.lexists(path)
        if existing_key:
            _require_private_file(path, TICKET_KEY_ENV)
            if path.stat().st_nlink != 1:
                raise ServiceError("hard-linked key")
        # The loader honors environment overrides before its explicit default.
        # Never consult an unrelated caller's master key during validation.
        override = os.environ.get("OZMA_CONTROLLER_MASTER_KEY_FILE")
        if os.environ.get("OZMA_CONTROLLER_KEY_PASSPHRASE_FILE") or (override and override != str(master)):
            raise ServiceError("conflicting master key override")
        login = None
        if (validate_only or previous is not None) and os.path.lexists(jwt):
            _require_private_file(jwt, "JWT key")
            login = load_jwt_keypair(jwt, master_key_path=master, create_if_missing=False)
        if previous is not None:
            # Check the point and login separation before provisioning a new signer.
            MediaTicketAuthority(login, None, previous, None)
        if validate_only and not existing_key:
            return None, previous
        pair = load_jwt_keypair(path, master_key_path=master, create_if_missing=not existing_key)
        if validate_only or previous is not None:
            MediaTicketAuthority(login, pair, None, previous)
        return pair, previous
    except (KeyError, OSError, RuntimeError, ValueError) as exc:
        overlap = (f" {PREVIOUS_TICKET_KEY_ENV} requires a separate private file containing "
                   "only a distinct raw Ed25519 public key." if PREVIOUS_TICKET_KEY_ENV in env else "")
        raise ServiceError(
            f"{TICKET_KEY_ENV} requires an isolated absolute path in a private directory "
            f"and a valid private signing key distinct from login ({type(exc).__name__}).{overlap}"
        ) from None

def _validate_jellyfin_syntax(env: Mapping[str, str]) -> None:
    present = [bool(env.get(name, "").strip()) for name in JELLYFIN_ENV]
    if any(present) and not all(present):
        raise ServiceError("Jellyfin requires URL, API key, and viewer user ID together.")
    if not any(present):
        return
    try:
        page_size = int(env.get("OZMA_JELLYFIN_PAGE_SIZE", "200").strip())
    except ValueError as exc:
        raise ServiceError("OZMA_JELLYFIN_PAGE_SIZE must be an integer from 1 to 1000.") from exc
    if not 1 <= page_size <= 1000:
        raise ServiceError("OZMA_JELLYFIN_PAGE_SIZE must be an integer from 1 to 1000.")
    mappings_raw = env.get("OZMA_JELLYFIN_PATH_MAPPINGS", "").strip()
    try:
        path_mappings = json.loads(mappings_raw) if mappings_raw else {}
    except json.JSONDecodeError as exc:
        raise ServiceError("OZMA_JELLYFIN_PATH_MAPPINGS must be a JSON object.") from exc
    if (
        not isinstance(path_mappings, dict) or len(path_mappings) > 64
        or any(
            not isinstance(server, str) or not isinstance(local, str)
            for server, local in path_mappings.items()
        )
    ):
        raise ServiceError(
            "OZMA_JELLYFIN_PATH_MAPPINGS must map up to 64 server paths to local paths."
        )
    JellyfinCatalogAdapter(
        env["OZMA_JELLYFIN_URL"].strip(),
        env["OZMA_JELLYFIN_API_KEY"].strip(),
        env["OZMA_JELLYFIN_USER_ID"].strip(),
        page_size=page_size,
        path_mappings=path_mappings,
    )


def _validate_shared_playback_config(
    env: Mapping[str, str], checks: list[dict[str, Any]]
) -> None:
    raw = env.get(PLAYBACK_DB_ENV, "").strip()
    if not raw:
        _check(
            checks, "shared_playback_config", True,
            "optional shared playback owner store disabled (process-local default)",
        )
        return
    try:
        path = _private_database_path(raw, PLAYBACK_DB_ENV)
        _check_playback_database_path(path, env)
        if not path.exists() and not path.is_symlink():
            detail = f"shared playback database will be created privately in {path.parent}"
        elif path.exists():
            detail = f"shared playback database path is isolated: {path}"
        else:
            detail = f"shared playback database path is isolated: {path}"
    except ServiceError as exc:
        _check(checks, "shared_playback_config", False, str(exc))
    else:
        _check(checks, "shared_playback_config", True, detail)


def _validate_catalog_config(env: Mapping[str, str], checks: list[dict[str, Any]]) -> None:
    base_values = {name: env.get(name, "").strip() for name in REQUIRED_MEDIA_ENV}
    missing = [name for name, value in base_values.items() if not value]
    if missing:
        _check(
            checks, "media_catalog_config", False,
            "missing required media catalog settings: " + ", ".join(missing),
        )
        return
    scope = base_values["OZMA_MEDIA_PRINCIPAL_SCOPE"]
    _check(
        checks, "media_principal_scope",
        bool(re.fullmatch(r"[A-Za-z0-9._:@/-]{1,256}", scope)),
        "principal scope format is valid" if re.fullmatch(r"[A-Za-z0-9._:@/-]{1,256}", scope)
        else "principal scope has an invalid format",
    )
    index_path = _lexical_abs(base_values["OZMA_MEDIA_INDEX_PATH"], "OZMA_MEDIA_INDEX_PATH")
    try:
        _reject_live_path(index_path, "media index")
    except ServiceError as exc:
        _check(checks, "media_index_path", False, str(exc))
    else:
        _check(checks, "media_index_path", True, f"media index path is isolated: {index_path}")
    if index_path.exists():
        _check(checks, "media_index_exists", *_private_file_check(index_path))
    else:
        _check(checks, "media_index_exists", True, "media index will be created privately by the scan or controller")
    try:
        _validate_jellyfin_syntax(env)
    except (ServiceError, ValueError) as exc:
        _check(checks, "jellyfin_config", False, str(exc))
    else:
        configured = all(env.get(name, "").strip() for name in JELLYFIN_ENV)
        _check(
            checks, "jellyfin_config", True,
            "optional Jellyfin upstream configured (syntax validated)" if configured
            else "optional Jellyfin upstream not configured",
        )
    try:
        if index_path.exists():
            runtime = configured_runtime(dict(env))
            if runtime is None:
                raise ServiceError("media catalog runtime is disabled.")
            index, _adapter, runtime_scope, runtime_user = runtime
            if Path(index.path) != index_path:
                raise ServiceError("configured media catalog index path drifted.")
            if runtime_scope != scope:
                raise ServiceError("configured media catalog scope drifted.")
            if runtime_user != base_values["OZMA_MEDIA_PRINCIPAL_USER_ID"]:
                raise ServiceError("configured media catalog principal user drifted.")
            _check(checks, "media_catalog_config", True, "media catalog runtime configuration is valid")
        else:
            _validate_jellyfin_syntax(env)
            if not all(env.get(name, "").strip() for name in JELLYFIN_ENV):
                roots = configured_source_roots(dict(env))
                if not roots:
                    raise ServiceError("A native-only catalog requires OZMA_MEDIA_SOURCE_ROOTS.")
            _check(checks, "media_catalog_config", True, "media catalog configuration is valid")
    except (ServiceError, ValueError, CatalogError, OSError) as exc:
        _check(checks, "media_catalog_config", False, str(exc))


def _validate_service(
    root: str | Path | None, env_file: str | Path | None
) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    try:
        given_root = _lexical_abs(root, "--root") if root is not None else None
        env_path = _lexical_abs(env_file, "--env-file") if env_file is not None else None
        if env_path is None:
            if given_root is None:
                raise ServiceError("--root or --env-file is required.")
            env_path = given_root / "media.env"
    except ServiceError as exc:
        _check(checks, "arguments", False, str(exc))
        return {"ok": False, "checks": checks, "config": {}}

    ok, detail = _private_file_check(env_path)
    _check(checks, "env_file", ok, detail)
    if not env_path.exists() or env_path.is_symlink():
        return {"ok": False, "checks": checks, "config": {}}
    try:
        env = _read_env_file(env_path)
    except ServiceError as exc:
        _check(checks, "env_parse", False, str(exc))
        return {"ok": False, "checks": checks, "config": {}}
    _check(checks, "env_parse", True, "environment file parsed")

    env_root_value = env.get(SERVICE_ROOT_ENV, "").strip()
    try:
        if given_root is None:
            if not env_root_value:
                raise ServiceError(f"{SERVICE_ROOT_ENV} is missing from the environment file.")
            root_path = _lexical_abs(env_root_value, SERVICE_ROOT_ENV)
        else:
            root_path = given_root
            if env_root_value and _lexical_abs(env_root_value, SERVICE_ROOT_ENV) != root_path:
                raise ServiceError(f"{SERVICE_ROOT_ENV} does not match --root.")
        _reject_live_path(root_path, "service root")
        _reject_live_path(env_path, "environment file")
    except ServiceError as exc:
        _check(checks, "service_root", False, str(exc))
        return {"ok": False, "checks": checks, "config": {}}
    config = _safe_config(root_path, env_path, env)
    # Reject collisions before user authentication opens its lock or the
    # catalog touches SQLite sidecars.
    if TICKET_KEY_ENV in env or PREVIOUS_TICKET_KEY_ENV in env:
        try:
            pair, previous = _media_ticket_keys(root_path, env, validate_only=True)
        except ServiceError as exc:
            name = PREVIOUS_TICKET_KEY_ENV if PREVIOUS_TICKET_KEY_ENV in env else TICKET_KEY_ENV
            _check(checks, name.lower(), False, str(exc))
            return {"ok": False, "checks": checks, "config": config}
        else:
            _check(checks, TICKET_KEY_ENV.lower(), True, "dedicated media ticket key validated"
                   if pair else "dedicated media ticket key will be created on startup")
            if previous is not None:
                _check(checks, PREVIOUS_TICKET_KEY_ENV.lower(), True, "previous verification key validated")
    _check(checks, "service_root", *_private_dir_check(root_path))
    for relative in SERVICE_DIRECTORIES:
        ok, detail = _private_dir_check(root_path / relative)
        _check(checks, f"directory:{relative}", ok, detail)

    host = env.get("OZMA_API_HOST", "").strip()
    _check(
        checks, "api_host", _loopback_host(host),
        f"controller binds loopback ({host})" if _loopback_host(host)
        else "OZMA_API_HOST must be a loopback address for the local service",
    )
    port_ok = False
    port_detail = "OZMA_API_PORT must be an integer from 1 to 65535"
    try:
        port = int(env.get("OZMA_API_PORT", "").strip())
        port_ok = 1 <= port <= 65535
        if port_ok:
            port_detail = f"controller port is {port}"
    except ValueError:
        pass
    _check(checks, "api_port", port_ok, port_detail)

    _check(
        checks, "auth_enabled", _truthy(env.get("OZMA_AUTH")),
        "OZMA_AUTH must enable named-user authentication" if not _truthy(env.get("OZMA_AUTH"))
        else "named-user authentication is enabled",
    )
    if not any(env.get(name, "").strip() for name in ("OZMA_AUTH_PASSWORD", "OZMA_AUTH_PASSWORD_HASH")):
        _check(checks, "auth_password", False, "OZMA_AUTH_PASSWORD or OZMA_AUTH_PASSWORD_HASH is required")
    else:
        auth_password = env.get("OZMA_AUTH_PASSWORD", "").strip()
        if auth_password:
            try:
                _validate_password_value(auth_password, "OZMA_AUTH_PASSWORD")
            except ServiceError as exc:
                _check(checks, "auth_password", False, str(exc))
            else:
                _check(checks, "auth_password", True, "controller auth password material is configured")
        else:
            _check(checks, "auth_password", True, "controller auth password hash is configured")

    login_username = env.get(LOGIN_USERNAME_ENV, "").strip()
    login_password = env.get(LOGIN_PASSWORD_ENV, "").strip()
    if login_password:
        try:
            _validate_password_value(login_password, f"{LOGIN_PASSWORD_ENV}")
        except ServiceError as exc:
            _check(checks, "credential_format", False, str(exc))
        else:
            _check(checks, "credential_format", True, "named-user credentials have safe env characters")
    else:
        _check(checks, "credential_format", False, f"{LOGIN_PASSWORD_ENV} is missing")
    principal_user_id = env.get("OZMA_MEDIA_PRINCIPAL_USER_ID", "").strip()
    users_path_raw = env.get("OZMA_USERS_PATH", "").strip()
    if not login_username or not login_password:
        _check(checks, "service_login", False, f"{LOGIN_USERNAME_ENV} and {LOGIN_PASSWORD_ENV} are required")
    elif not users_path_raw:
        _check(checks, "service_login", False, "OZMA_USERS_PATH is required")
    else:
        try:
            users_path = _lexical_abs(users_path_raw, "OZMA_USERS_PATH")
            ok, detail = _private_file_check(users_path)
            _check(checks, "users_file", ok, detail)
            if ok:
                manager = UserManager(users_path)
                user = manager.authenticate(login_username, login_password)
                if user is None:
                    _check(checks, "service_login", False, "named media login credentials are invalid")
                elif user.id != principal_user_id:
                    _check(checks, "service_login", False, "named media login user does not match OZMA_MEDIA_PRINCIPAL_USER_ID")
                elif user.role != "owner":
                    _check(checks, "service_login", False, "named media login user must have owner role for admin media health")
                else:
                    _check(checks, "service_login", True, f"named media login resolves to bound owner {user.username}")
        except (ServiceError, ValueError, OSError) as exc:
            _check(checks, "service_login", False, str(exc))

    for name in ("OZMA_JWT_KEY_FILE", "OZMA_CONTROLLER_MASTER_KEY_FILE"):
        value = env.get(name, "").strip()
        if not value:
            _check(checks, name.lower(), False, f"{name} is required")
            continue
        try:
            path = _lexical_abs(value, name)
            _reject_live_path(path, name)
            if path.exists():
                ok, detail = _private_file_check(path)
            elif name == "OZMA_CONTROLLER_MASTER_KEY_FILE":
                ok, detail = False, f"{path} is missing; run setup to create the controller master key"
            else:
                ok, detail = _private_dir_check(path.parent)
                detail = f"{path} will be created in private state directory" if ok else detail
            _check(checks, name.lower(), ok, detail)
        except ServiceError as exc:
            _check(checks, name.lower(), False, str(exc))

    if _truthy(env.get("OZMA_JELLYFIN_COMPAT")):
        compat_db_raw = env.get("OZMA_JELLYFIN_COMPAT_DB", "").strip()
        compat_name = env.get("OZMA_JELLYFIN_COMPAT_SERVER_NAME", "Ozma").strip() or "Ozma"
        if not compat_db_raw:
            _check(checks, "jellyfin_compat_config", False, "OZMA_JELLYFIN_COMPAT_DB is required when compatibility is enabled")
        elif not compat_name or len(compat_name) > 128:
            _check(checks, "jellyfin_compat_config", False, "OZMA_JELLYFIN_COMPAT_SERVER_NAME must be 1 to 128 characters")
        else:
            try:
                compat_db = _lexical_abs(compat_db_raw, "OZMA_JELLYFIN_COMPAT_DB")
                _reject_live_path(compat_db, "Jellyfin compatibility database")
                if compat_db.exists():
                    ok, detail = _private_file_check(compat_db)
                else:
                    ok, detail = _private_dir_check(compat_db.parent)
                    detail = f"{compat_db} will be created in private state directory" if ok else detail
                _check(checks, "jellyfin_compat_config", ok, detail)
            except ServiceError as exc:
                _check(checks, "jellyfin_compat_config", False, str(exc))
    else:
        _check(checks, "jellyfin_compat_config", True, "optional Jellyfin compatibility facade disabled")

    sources: tuple[Path, ...] = ()
    try:
        sources = configured_source_roots(dict(env))
        if not sources:
            raise ValueError("OZMA_MEDIA_SOURCE_ROOTS is required.")
        for source in sources:
            info = source.lstat()
            if stat.S_IMODE(info.st_mode) & 0o022:
                raise ValueError(f"source root {source} must not be group/world writable")
        _check(checks, "media_source_roots", True, f"{len(sources)} private-confined source root(s) configured")
    except (ValueError, OSError) as exc:
        _check(checks, "media_source_roots", False, str(exc))

    encoder_declared = "OZMA_MEDIA_HLS_VIDEO_ENCODER" in env and bool(
        env.get("OZMA_MEDIA_HLS_VIDEO_ENCODER", "").strip()
    )
    _check(
        checks, "hls_encoder_explicit", encoder_declared,
        "OZMA_MEDIA_HLS_VIDEO_ENCODER is explicit" if encoder_declared
        else "OZMA_MEDIA_HLS_VIDEO_ENCODER must be set explicitly (use libx264 for CPU fallback)",
    )
    selected_encoder = ""
    hls_encoder_config_ok = False
    hls_root: Path | None = None
    try:
        hls_root = configured_hls_root(dict(env))
        if hls_root is None:
            raise ValueError("OZMA_MEDIA_HLS_ROOT is required.")
        _reject_live_path(hls_root, "HLS root")
    except (ValueError, ServiceError) as exc:
        _check(checks, "hls_root", False, str(exc))
    else:
        _check(checks, "hls_root", True, f"HLS root is private: {hls_root}")
        try:
            free = shutil.disk_usage(hls_root).free
            _check(
                checks, "hls_disk_space", free >= HLS_MIN_FREE_BYTES,
                f"{free // (1024 * 1024)} MiB free" if free >= HLS_MIN_FREE_BYTES
                else f"less than {HLS_MIN_FREE_BYTES // (1024 * 1024)} MiB free",
            )
        except OSError as exc:
            _check(checks, "hls_disk_space", False, f"HLS root disk space is unavailable: {exc}")
    try:
        encoder, gpu_index = configured_hls_video_encoder(dict(env))
        selected_encoder = encoder
        if encoder not in {"libx264", "h264_nvenc"}:
            raise ValueError("HLS encoder must be libx264 or h264_nvenc.")
        if encoder == "h264_nvenc" and gpu_index is None:
            raise ValueError("h264_nvenc requires an explicit GPU index.")
        hls_encoder_config_ok = True
        _check(
            checks, "hls_video_encoder", True,
            f"HLS encoder is {encoder}" + (f" (GPU {gpu_index})" if gpu_index is not None else " (explicit CPU fallback)"),
        )
    except ValueError as exc:
        _check(checks, "hls_video_encoder", False, str(exc))

    _validate_catalog_config(env, checks)
    _validate_shared_playback_config(env, checks)

    ffmpeg = shutil.which("ffmpeg")
    ffprobe = shutil.which("ffprobe")
    _check(
        checks, "media_tools", bool(ffmpeg and ffprobe),
        f"ffmpeg and ffprobe available ({ffmpeg}, {ffprobe})" if ffmpeg and ffprobe
        else "ffmpeg and ffprobe are required on PATH",
    )
    if ffmpeg and ffprobe and hls_encoder_config_ok:
        try:
            inventory = discover_ffmpeg_build(ffmpeg=ffmpeg, ffprobe=ffprobe, timeout_seconds=10)
            encoder_ok = selected_encoder in inventory.encoders
            decoder_ok = "h264" in inventory.decoders
            for label, passed, detail in (
                (f"ffmpeg_encoder:{selected_encoder}", encoder_ok,
                 f"selected encoder {selected_encoder} is available" if encoder_ok
                 else f"FFmpeg build lacks encoder {selected_encoder}"),
                ("ffmpeg_decoder:h264", decoder_ok,
                 "H.264 decoding is available" if decoder_ok
                 else "FFmpeg build lacks the H.264 decoder required for local HLS"),
            ):
                _check(checks, label, passed, detail)
            if selected_encoder == "h264_nvenc":
                _check(checks, "cpu_fallback_note", True, "explicit CPU fallback: set OZMA_MEDIA_HLS_VIDEO_ENCODER=libx264")
        except Exception as exc:  # noqa: BLE001 - sanitized inventory failure
            _check(checks, "ffmpeg_inventory", False, f"FFmpeg inventory failed: {type(exc).__name__}")

    return {"ok": all(item["ok"] for item in checks), "checks": checks, "config": config}


def validate_service(root: str | Path | None = None, env_file: str | Path | None = None) -> dict[str, Any]:
    return _validate_service(root, env_file)


def _pid_info(root: Path) -> dict[str, Any] | None:
    pid_path = _service_paths(root)["pid"]
    if not pid_path.exists() and not pid_path.is_symlink():
        return None
    try:
        _require_private_file(pid_path, "PID file")
        data = json.loads(pid_path.read_text(encoding="utf-8"))
    except (ServiceError, OSError, UnicodeDecodeError, json.JSONDecodeError):
        return None
    return data if isinstance(data, dict) else None


def _pid_is_managed(info: dict[str, Any]) -> bool:
    pid = info.get("pid")
    marker = info.get("marker")
    if not isinstance(pid, int) or pid <= 1 or not isinstance(marker, str) or not marker:
        return False
    try:
        raw = Path(f"/proc/{pid}/environ").read_bytes()
    except OSError:
        return False
    expected = f"OZMA_MEDIA_SERVICE_PID_MARKER={marker}".encode()
    return expected in raw.split(b"\0")


_SPAWNED_PROCESSES: dict[int, subprocess.Popen[bytes]] = {}


def _process_is_zombie(pid: int) -> bool:
    try:
        text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
    except OSError:
        return False
    end = text.rfind(")")
    if end < 0 or end + 2 >= len(text):
        return False
    return text[end + 2:end + 3] == "Z"


def _pid_alive(info: dict[str, Any] | None) -> bool:
    if not info:
        return False
    pid = info.get("pid")
    if not isinstance(pid, int) or pid <= 1:
        return False
    if not _pid_is_managed(info):
        return False
    if _process_is_zombie(pid):
        return False
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    return True


def _remove_pid_file(
    root: Path,
    *,
    expected_pid: int | None,
    expected_marker: str | None,
) -> bool:
    pid_path = _service_paths(root)["pid"]
    info = _pid_info(root)
    if (
        info is None
        or info.get("pid") != expected_pid
        or info.get("marker") != expected_marker
    ):
        return False
    try:
        pid_path.unlink()
        return True
    except FileNotFoundError:
        return False


def _free_port(host: str, port: int) -> tuple[bool, str]:
    bind = "127.0.0.1" if host == "localhost" else host
    family = socket.AF_INET6 if ":" in bind else socket.AF_INET
    sock = socket.socket(family, socket.SOCK_STREAM)
    try:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind((bind, port))
        return True, f"port {port} is available on {bind}"
    except OSError as exc:
        return False, f"port {port} is unavailable on {bind}: {exc.strerror or type(exc).__name__}"
    finally:
        sock.close()


def _preflight_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    skip_upstream: bool = False,
    timeout: float = 5.0,
) -> dict[str, Any]:
    base = _validate_service(root, env_file)
    checks = list(base["checks"])
    config = dict(base.get("config", {}))
    if not base["ok"]:
        return {"ok": False, "checks": checks, "config": config}
    try:
        root_path, env_path, env = _load_service(root, env_file, require_private=True)
    except ServiceError as exc:
        _check(checks, "preflight_load", False, str(exc))
        return {"ok": False, "checks": checks, "config": config}

    host = env.get("OZMA_API_HOST", "").strip()
    port = int(env.get("OZMA_API_PORT", "").strip())
    pid_info = _pid_info(root_path)
    if _pid_alive(pid_info):
        _check(checks, "controller_port", True, f"managed controller already running on port {port} (pid {pid_info.get('pid')})")
    else:
        _check(checks, "controller_port", *_free_port(host, port))
    if pid_info is not None and not _pid_alive(pid_info):
        _check(checks, "managed_state", True, "stale PID file will be ignored/removed on start")
    elif pid_info is not None:
        _check(checks, "managed_state", True, f"managed controller process {pid_info.get('pid')} is alive")
    else:
        _check(checks, "managed_state", True, "no managed controller process is recorded")

    configured = all(env.get(name, "").strip() for name in JELLYFIN_ENV)
    if not configured:
        _check(checks, "jellyfin_upstream", True, "optional Jellyfin upstream not configured")
    elif skip_upstream:
        _check(checks, "jellyfin_upstream", True, "optional Jellyfin upstream check skipped")
    else:
        origin = env["OZMA_JELLYFIN_URL"].strip().rstrip("/")
        token = env["OZMA_JELLYFIN_API_KEY"].strip()
        user_id = env["OZMA_JELLYFIN_USER_ID"].strip()
        detail = ""
        passed = False
        try:
            with httpx.Client(timeout=timeout, trust_env=False, follow_redirects=False) as client:
                response = client.get(
                    f"{origin}/Users/Me",
                    headers={"Authorization": jellyfin_authorization_header(token)},
                )
            if response.status_code != 200:
                detail = f"Jellyfin /Users/Me returned HTTP {response.status_code}"
            else:
                try:
                    identity = response.json()
                except ValueError:
                    identity = None
                if not isinstance(identity, dict) or identity.get("Id") != user_id:
                    detail = "Jellyfin /Users/Me did not match the configured viewer"
                else:
                    passed = True
                    detail = "Jellyfin /Users/Me matched the configured viewer"
        except Exception as exc:  # noqa: BLE001 - never include credentials or response body
            detail = f"Jellyfin upstream check failed: {type(exc).__name__}"
        _check(checks, "jellyfin_upstream", passed, detail)

    return {"ok": all(item["ok"] for item in checks), "checks": checks, "config": config}


def preflight_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    skip_upstream: bool = False,
    timeout: float = 5.0,
) -> dict[str, Any]:
    return _preflight_service(root, env_file, skip_upstream=skip_upstream, timeout=timeout)


def _base_tool_env(root: Path, entries: Mapping[str, str]) -> dict[str, str]:
    base: dict[str, str] = {}
    for name in ("PATH", "LANG", "LC_ALL", "LC_CTYPE", "TZ"):
        value = os.environ.get(name)
        if value:
            base[name] = value
    home = root / "home"
    base.update({
        "HOME": str(home),
        "USER": os.environ.get("USER", "ozma-media"),
        "LOGNAME": os.environ.get("LOGNAME", os.environ.get("USER", "ozma-media")),
        "TMPDIR": str(root / "tmp"),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_STATE_HOME": str(home / ".local" / "state"),
        "XDG_DATA_HOME": str(home / ".local" / "share"),
        "PYTHONDONTWRITEBYTECODE": "1",
        "PYTHONUNBUFFERED": "1",
    })
    base.update(entries)
    return base


def _install_service_environment(root: Path, entries: Mapping[str, str]) -> None:
    """Install only this service's environment, preserving the PID safety marker."""
    marker = os.environ.get("OZMA_MEDIA_SERVICE_PID_MARKER")
    for key in list(os.environ):
        if key.startswith("OZMA_"):
            os.environ.pop(key, None)
    os.environ.update(_base_tool_env(root, entries))
    os.environ.setdefault("OZMA_MOBILE_STATE_DIR", str(root / "state" / "mobile_state"))
    os.environ.setdefault("OZMA_NODE_COMPONENT_STORE", str(root / "state" / "node_components"))
    os.environ.setdefault("OZMA_DATA_DIR", str(root / "state"))
    os.environ.setdefault("OZMA_NODE_TOKEN_STORE", str(root / "state" / "node_tokens.json"))
    os.environ["OZMA_GRAPHQL"] = "0"
    os.environ.setdefault("OZMA_MEDIA_ROUTER", "1")
    if marker:
        os.environ["OZMA_MEDIA_SERVICE_PID_MARKER"] = marker


def _allowed_surface_path(path: str, compat_runtime: Any | None) -> bool:
    if path in {"/health", "/api/v1/auth/token", "/api/v1/users/me"}:
        return True
    if path == "/ui" or path.startswith("/ui/"):
        return True
    if path == "/api/v1/media" or path.startswith("/api/v1/media/"):
        return True
    if compat_runtime is not None and (
        compat_runtime.is_public_path(path) or compat_runtime.is_protected_path(path)
    ):
        return True
    return False


def _build_media_app(root: Path, entries: Mapping[str, str]):
    """Build the production app with only media/auth/optional-compat dependencies."""
    _install_service_environment(root, entries)
    from fastapi.responses import JSONResponse
    from controller.api import build_app
    from controller.auth import AuthConfig, load_jwt_keypair
    from controller.jellyfin_compat import JellyfinCompatibilityRuntime
    from controller.media_catalog_runtime import configured_runtime
    from controller.media_router import MediaRouter, MediaRouterConfig
    from controller.scenarios import ScenarioManager
    from controller.state import AppState
    from controller.users import UserManager

    users_path = _lexical_abs(entries["OZMA_USERS_PATH"], "OZMA_USERS_PATH")
    media_ticket_keypair, previous_public_key = _media_ticket_keys(root, entries)
    users = UserManager(users_path)
    jwt_keypair = load_jwt_keypair(
        _lexical_abs(entries["OZMA_JWT_KEY_FILE"], "OZMA_JWT_KEY_FILE"),
        master_key_path=_lexical_abs(
            entries["OZMA_CONTROLLER_MASTER_KEY_FILE"],
            "OZMA_CONTROLLER_MASTER_KEY_FILE",
        ),
    )
    auth_config = AuthConfig(enabled=True, wireguard_bypass_subnets=[])
    runtime = configured_runtime()
    if runtime is None:
        raise ServiceError("media catalog runtime is not configured.")
    principal_user_id = entries.get("OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID", "").strip()
    if not principal_user_id:
        principal_user_id = entries.get("OZMA_MEDIA_PRINCIPAL_USER_ID", "").strip()
    media_router_runtime = None
    if _truthy(entries.get("OZMA_MEDIA_ROUTER", "1")):
        media_router_runtime = (MediaRouter(MediaRouterConfig.from_env()), principal_user_id)
    compat_runtime = None
    if _truthy(entries.get("OZMA_JELLYFIN_COMPAT")):
        compat_db_raw = entries.get("OZMA_JELLYFIN_COMPAT_DB", "").strip()
        if not compat_db_raw:
            raise ServiceError(
                "OZMA_JELLYFIN_COMPAT requires an absolute OZMA_JELLYFIN_COMPAT_DB path."
            )
        compat_db = _lexical_abs(compat_db_raw, "OZMA_JELLYFIN_COMPAT_DB")
        _reject_live_path(compat_db, "Jellyfin compatibility database")
        if not compat_db.parent.exists():
            os.makedirs(compat_db.parent, mode=0o700, exist_ok=True)
        if compat_db.parent == root or root in compat_db.parent.parents:
            _ensure_dir(compat_db.parent, tighten=True)
        compat_runtime = JellyfinCompatibilityRuntime(
            user_manager=users,
            database_path=compat_db,
            server_name=entries.get("OZMA_JELLYFIN_COMPAT_SERVER_NAME", "Ozma"),
        )
    state = AppState()
    scenarios = ScenarioManager(root / "state" / "scenarios.json", state)
    app = build_app(
        state,
        scenarios,
        auth_config=auth_config,
        user_manager=users,
        jwt_keypair=jwt_keypair,
        media_ticket_keypair=media_ticket_keypair,
        media_ticket_previous_public_key=previous_public_key,
        media_router_runtime=media_router_runtime,
        jellyfin_compat_runtime=compat_runtime,
    )
    # Production startup (api._startup) re-runs configured_runtime() and starts
    # run_catalog_sync when Jellyfin is configured. Seed the same runtime now so
    # requests and tests never observe a half-configured app.
    app.state.media_catalog_runtime = runtime
    app.state.media_index = runtime[0]

    @app.middleware("http")
    async def media_surface_allowlist(request, call_next):
        if not _allowed_surface_path(request.url.path, compat_runtime):
            return JSONResponse(status_code=404, content={"detail": "Not Found"})
        return await call_next(request)

    return app, runtime, compat_runtime


def _serve_media_controller(root: Path, entries: Mapping[str, str]) -> None:
    app, _runtime, _compat = _build_media_app(root, entries)
    host = entries["OZMA_API_HOST"].strip()
    port = int(entries["OZMA_API_PORT"].strip())
    import uvicorn

    config = uvicorn.Config(
        app,
        host=host,
        port=port,
        workers=1,
        loop="asyncio",
        ws="none",
        lifespan="on",
        proxy_headers=False,
        access_log=False,
        log_level="info",
    )
    uvicorn.Server(config).run()


def _write_private_atomic_nofollow(path: Path, data: bytes) -> None:
    try:
        if path.exists() or path.is_symlink():
            info = path.lstat()
            if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
                raise ServiceError(f"{path} must be a regular, non-symlink file.")
    except OSError as exc:
        raise ServiceError(f"{path} is unavailable.") from exc
    write_private_file(path, data)


def _setup_service(
    root: str | Path,
    *,
    env_file: str | Path | None = None,
    host: str = DEFAULT_HOST,
    port: int = DEFAULT_PORT,
    scope: str = DEFAULT_SCOPE,
    username: str | None = None,
    password: str | None = None,
    jellyfin_url: str | None = None,
    jellyfin_api_key: str | None = None,
    jellyfin_user_id: str | None = None,
    jellyfin_page_size: int | None = None,
    jellyfin_compat: bool = False,
    jellyfin_compat_db: str | None = None,
    jellyfin_compat_server_name: str = "Ozma",
    shared_playback: bool = False,
    hls_encoder: str = DEFAULT_ENCODER,
    gpu_index: int | None = None,
    force: bool = False,
) -> dict[str, Any]:
    root_path = _lexical_abs(root, "--root")
    if root_path == Path("/"):
        raise ServiceError("Service root must not be /.")
    _reject_live_path(root_path, "service root")
    env_path = (
        _lexical_abs(env_file, "--env-file") if env_file is not None else root_path / "media.env"
    )
    _reject_live_path(env_path, "environment file")
    if not _loopback_host(host):
        raise ServiceError("Local media service setup requires a loopback --host.")
    if isinstance(port, bool) or not isinstance(port, int) or not 1 <= port <= 65535:
        raise ServiceError("--port must be an integer from 1 to 65535.")
    if port == 7380:
        raise ServiceError("Port 7380 is reserved for the existing controller; choose an isolated port.")
    if not re.fullmatch(r"[A-Za-z0-9._:@/-]{1,256}", scope):
        raise ServiceError("--scope has an invalid format.")
    username = username or DEFAULT_USERNAME
    if not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", username):
        raise ServiceError("--username has an invalid format.")
    if password is not None:
        _validate_password_value(password, "--password")
    if not jellyfin_compat_server_name or len(jellyfin_compat_server_name) > 128 or _has_control_or_surrounding_space(jellyfin_compat_server_name):
        raise ServiceError("--jellyfin-compat-server-name must be 1 to 128 printable characters.")
    compat_db_path: Path | None = None
    if jellyfin_compat:
        compat_db_path = (
            _lexical_abs(jellyfin_compat_db, "--jellyfin-compat-db")
            if jellyfin_compat_db is not None
            else root_path / "state" / "jellyfin-compat.sqlite"
        )
        _reject_live_path(compat_db_path, "Jellyfin compatibility database")
    elif jellyfin_compat_db is not None:
        raise ServiceError("--jellyfin-compat-db requires --jellyfin-compat.")
    if hls_encoder not in {"libx264", "h264_nvenc"}:
        raise ServiceError("--hls-encoder must be libx264 or h264_nvenc.")
    if hls_encoder == "libx264" and gpu_index is not None:
        raise ServiceError("--gpu-index requires --hls-encoder h264_nvenc.")
    if hls_encoder == "h264_nvenc":
        if gpu_index is None:
            gpu_index = 0
        if isinstance(gpu_index, bool) or not isinstance(gpu_index, int) or gpu_index < 0:
            raise ServiceError("--gpu-index must be a nonnegative integer.")
    jellyfin_values = {
        "OZMA_JELLYFIN_URL": (jellyfin_url or "").strip(),
        "OZMA_JELLYFIN_API_KEY": (jellyfin_api_key or "").strip(),
        "OZMA_JELLYFIN_USER_ID": (jellyfin_user_id or "").strip(),
    }
    if jellyfin_page_size is not None:
        jellyfin_values["OZMA_JELLYFIN_PAGE_SIZE"] = str(jellyfin_page_size)
    _validate_jellyfin_syntax(jellyfin_values)

    if root_path.exists() or root_path.is_symlink():
        root_info = root_path.lstat()
        if stat.S_ISLNK(root_info.st_mode) or not stat.S_ISDIR(root_info.st_mode):
            raise ServiceError(f"Service root {root_path} must be a real directory.")
        ok, _detail = _private_dir_check(root_path)
        if not ok:
            _ensure_dir(root_path, tighten=True)
    else:
        os.makedirs(root_path, mode=0o700, exist_ok=True)
        _ensure_dir(root_path, tighten=True)
    prepare_options = {
        "host": host,
        "port": port,
        "scope": scope,
        "username": username,
        "password": password,
        "jellyfin_values": jellyfin_values,
        "jellyfin_page_size": jellyfin_page_size,
        "compat_db_path": compat_db_path,
        "jellyfin_compat_server_name": jellyfin_compat_server_name,
        "shared_playback": shared_playback,
        "hls_encoder": hls_encoder,
        "gpu_index": gpu_index,
        "force": force,
    }
    with _service_owner_lock(root_path):
        return _setup_service_prepare(root_path, env_path, **prepare_options)


def _setup_service_prepare(
    root_path: Path,
    env_path: Path,
    *,
    host: str,
    port: int,
    scope: str,
    username: str,
    password: str | None,
    jellyfin_values: Mapping[str, str],
    jellyfin_page_size: int | None,
    compat_db_path: Path | None,
    jellyfin_compat_server_name: str,
    shared_playback: bool,
    hls_encoder: str,
    gpu_index: int | None,
    force: bool,
) -> dict[str, Any]:
    for relative in SERVICE_DIRECTORIES:
        _ensure_dir(root_path / relative, tighten=True)
    env_parent = env_path.parent
    if not env_parent.exists():
        os.makedirs(env_parent, mode=0o700, exist_ok=True)
    if env_parent != Path("/") and root_path in env_parent.parents:
        _ensure_dir(env_parent, tighten=True)
    else:
        info = env_parent.lstat()
        if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
            raise ServiceError(f"Environment file directory {env_parent} is unsafe.")

    playback_db_path: Path | None = None
    if shared_playback:
        playback_db_path = root_path / "state" / "media-playback.sqlite"
        _reject_live_path(playback_db_path, "Shared playback database")
        playback_check_env = {
            PLAYBACK_DB_ENV: str(playback_db_path),
            "OZMA_MEDIA_INDEX_PATH": str(root_path / "state" / "media-index.sqlite"),
        }
        if compat_db_path is not None:
            playback_check_env["OZMA_JELLYFIN_COMPAT_DB"] = str(compat_db_path)
        _check_playback_database_path(playback_db_path, playback_check_env)

    existing_env: dict[str, str] = {}
    if env_path.exists() or env_path.is_symlink():
        if env_path.is_symlink() or not env_path.is_file():
            raise ServiceError(f"Environment file {env_path} is not a regular file.")
        if not force:
            _require_private_file(env_path, "Environment file")
            existing_env = _read_env_file(env_path)
            existing_root = existing_env.get(SERVICE_ROOT_ENV, "").strip()
            if existing_root and _lexical_abs(existing_root, SERVICE_ROOT_ENV) != root_path:
                raise ServiceError("Existing environment file belongs to a different service root.")
            return {
                "ok": True,
                "action": "unchanged",
                "already_configured": True,
                "root": str(root_path),
                "env_file": str(env_path),
                "config": _safe_config(root_path, env_path, existing_env),
                "detail": "Service already configured; no files were rewritten.",
            }
        try:
            existing_env = _read_env_file(env_path)
        except ServiceError:
            existing_env = {}

    if username is None or not username:
        username = DEFAULT_USERNAME
    if password is None:
        previous_password = existing_env.get(LOGIN_PASSWORD_ENV, "").strip()
        password = previous_password or secrets.token_urlsafe(24)

    users_path = root_path / "state" / "users.json"
    master_key_path = root_path / "state" / "controller-master.key"
    if not master_key_path.exists() and not master_key_path.is_symlink():
        try:
            write_private_file(master_key_path, secrets.token_bytes(32))
        except OSError as exc:
            raise ServiceError(f"Could not create the controller master key: {exc}") from exc
    else:
        ok, detail = _private_file_check(master_key_path)
        if not ok:
            raise ServiceError(f"Controller master key is unsafe: {detail}")
    previous_umask = os.umask(0o077)
    try:
        users = UserManager(users_path)
        user = users.get_by_username(username)
        if user is None:
            user = users.create_user(username, "Media Owner", password, role="owner")
        else:
            users.update_user(user.id, password=password)
        if users_path.exists():
            os.chmod(users_path, 0o600)
        lock_path = users_path.with_suffix(".json.lock")
        if lock_path.exists():
            os.chmod(lock_path, 0o600)
    except (OSError, ValueError) as exc:
        raise ServiceError(f"Could not create the named media owner: {exc}") from exc
    finally:
        os.umask(previous_umask)

    media_root = root_path / "media"
    hls_root = root_path / "hls"
    entries: dict[str, str] = {
        SERVICE_ROOT_ENV: str(root_path),
        "OZMA_API_HOST": host,
        "OZMA_API_PORT": str(port),
        "OZMA_AUTH": "1",
        "OZMA_AUTH_PASSWORD": password,
        "OZMA_USERS_PATH": str(users_path),
        LOGIN_USERNAME_ENV: username,
        LOGIN_PASSWORD_ENV: password,
        "OZMA_JWT_KEY_FILE": str(root_path / "state" / "controller-jwt.key"),
        "OZMA_CONTROLLER_MASTER_KEY_FILE": str(root_path / "state" / "controller-master.key"),
        "OZMA_MEDIA_INDEX_PATH": str(root_path / "state" / "media-index.sqlite"),
        "OZMA_MEDIA_SOURCE_ROOTS": json.dumps([str(media_root)]),
        "OZMA_MEDIA_PRINCIPAL_SCOPE": scope,
        "OZMA_MEDIA_PRINCIPAL_USER_ID": user.id,
        "OZMA_MEDIA_HLS_ROOT": str(hls_root),
        "OZMA_MEDIA_HLS_VIDEO_ENCODER": hls_encoder,
        "OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID": user.id,
        "OZMA_AUDIO": "0",
        "OZMA_VIRTUAL_ONLY": "1",
    }
    if hls_encoder == "h264_nvenc":
        entries["OZMA_MEDIA_HLS_GPU_INDEX"] = str(gpu_index)
    if playback_db_path is not None:
        entries[PLAYBACK_DB_ENV] = str(playback_db_path)
    if compat_db_path is not None:
        entries["OZMA_JELLYFIN_COMPAT"] = "1"
        entries["OZMA_JELLYFIN_COMPAT_DB"] = str(compat_db_path)
        entries["OZMA_JELLYFIN_COMPAT_SERVER_NAME"] = jellyfin_compat_server_name
    for name, value in jellyfin_values.items():
        if value:
            entries[name] = value

    lines = [
        "# Ozma isolated local media service (generated by scripts/ozma_media_service.py).",
        "# Keep this file mode 0600; it may contain local credentials and an upstream token.",
        f"{SERVICE_ROOT_ENV}={root_path}",
        "# Authenticated loopback controller",
        f"OZMA_API_HOST={host}",
        f"OZMA_API_PORT={port}",
        "OZMA_AUTH=1",
        f"OZMA_AUTH_PASSWORD={password}",
        f"OZMA_USERS_PATH={users_path}",
        f"{LOGIN_USERNAME_ENV}={username}",
        f"{LOGIN_PASSWORD_ENV}={password}",
        f"OZMA_JWT_KEY_FILE={entries['OZMA_JWT_KEY_FILE']}",
        f"OZMA_CONTROLLER_MASTER_KEY_FILE={entries['OZMA_CONTROLLER_MASTER_KEY_FILE']}",
        "# Native media catalog and source library",
        f"OZMA_MEDIA_INDEX_PATH={entries['OZMA_MEDIA_INDEX_PATH']}",
        f"OZMA_MEDIA_SOURCE_ROOTS={entries['OZMA_MEDIA_SOURCE_ROOTS']}",
        f"OZMA_MEDIA_PRINCIPAL_SCOPE={scope}",
        f"OZMA_MEDIA_PRINCIPAL_USER_ID={user.id}",
        "# Optional shared playback owner store (opt-in SQLite lease coordination)",
    ]
    if playback_db_path is not None:
        lines.append(f"{PLAYBACK_DB_ENV}={playback_db_path}")
    else:
        lines.append(f"# {PLAYBACK_DB_ENV}={root_path / 'state' / 'media-playback.sqlite'}")
    lines.extend([
        "# HLS storage and explicit CPU fallback (libx264 is never implicit)",
        f"OZMA_MEDIA_HLS_ROOT={hls_root}",
        f"OZMA_MEDIA_HLS_VIDEO_ENCODER={hls_encoder}",
    ])
    if hls_encoder == "h264_nvenc":
        lines.append(f"OZMA_MEDIA_HLS_GPU_INDEX={gpu_index}")
    lines.extend([
        "# Local runtime isolation",
        f"OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID={user.id}",
        "OZMA_AUDIO=0",
        "OZMA_VIRTUAL_ONLY=1",
    ])
    if compat_db_path is not None:
        lines.extend([
            "# Optional Jellyfin MediaBrowser compatibility facade",
            "OZMA_JELLYFIN_COMPAT=1",
            f"OZMA_JELLYFIN_COMPAT_DB={compat_db_path}",
            f"OZMA_JELLYFIN_COMPAT_SERVER_NAME={jellyfin_compat_server_name}",
        ])
    else:
        lines.extend([
            "# Optional Jellyfin MediaBrowser compatibility facade:",
            "# OZMA_JELLYFIN_COMPAT=1",
            f"# OZMA_JELLYFIN_COMPAT_DB={root_path / 'state' / 'jellyfin-compat.sqlite'}",
            "# OZMA_JELLYFIN_COMPAT_SERVER_NAME=Ozma",
        ])
    if any(jellyfin_values.values()):
        lines.append("# Optional upstream Jellyfin viewer binding")
        for name in JELLYFIN_ENV:
            lines.append(f"{name}={jellyfin_values[name]}")
        if jellyfin_page_size is not None:
            lines.append(f"OZMA_JELLYFIN_PAGE_SIZE={jellyfin_page_size}")
    else:
        lines.extend([
            "# Optional upstream Jellyfin (all three required together):",
            "# OZMA_JELLYFIN_URL=https://jellyfin.example.invalid",
            "# OZMA_JELLYFIN_API_KEY=replace-with-viewer-api-key",
            "# OZMA_JELLYFIN_USER_ID=replace-with-jellyfin-viewer-id",
        ])
    _write_env_file(env_path, lines)
    _require_private_file(env_path, "Environment file")
    result = {
        "ok": True,
        "action": "updated" if existing_env else "created",
        "already_configured": False,
        "root": str(root_path),
        "env_file": str(env_path),
        "config": _safe_config(root_path, env_path, entries),
        "next_steps": [
            "Add synthetic or real media under the configured source root.",
            "Run preflight, scan, then start and health.",
        ],
    }
    return result


def setup_service(root: str | Path, **kwargs: Any) -> dict[str, Any]:
    return _setup_service(root, **kwargs)


def _scan_library(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    timeout: float = 120.0,
) -> dict[str, Any]:
    validation = _validate_service(root, env_file)
    if not validation["ok"]:
        return {"ok": False, "checks": validation["checks"], "config": validation.get("config", {})}
    root_path, env_path, env = _load_service(root, env_file, require_private=True)
    tool = REPO_ROOT / "scripts" / "register_local_media_library.py"
    if not tool.is_file():
        raise ServiceError(f"Existing media registration tool is missing: {tool}")
    subprocess_env = _base_tool_env(root_path, env)
    command = [
        sys.executable, str(tool),
        "--index", env["OZMA_MEDIA_INDEX_PATH"],
        "--principal-scope", env["OZMA_MEDIA_PRINCIPAL_SCOPE"],
    ]
    try:
        completed = subprocess.run(
            command, cwd=REPO_ROOT, env=subprocess_env,
            capture_output=True, text=True, timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        raise ServiceError("Native media registration timed out.") from exc
    if completed.returncode != 0:
        message = (completed.stderr or completed.stdout or "").strip().splitlines()
        raise ServiceError(
            "Native media registration failed"
            + (f": {message[-1][:300]}" if message else f" with exit {completed.returncode}")
        )
    try:
        payload = json.loads(completed.stdout.strip() or "{}")
    except json.JSONDecodeError as exc:
        raise ServiceError("Native media registration returned invalid JSON.") from exc
    if not isinstance(payload, dict) or "scanned" not in payload or "offers_published" not in payload:
        raise ServiceError("Native media registration returned an unexpected result.")
    index_path = Path(env["OZMA_MEDIA_INDEX_PATH"])
    if index_path.exists():
        ok, detail = _private_file_check(index_path)
        if not ok:
            raise ServiceError(f"Media index after scan is unsafe: {detail}")
    return {
        "ok": True,
        "tool": str(tool.relative_to(REPO_ROOT)),
        "scanned": payload["scanned"],
        "offers_published": payload["offers_published"],
        "index": str(index_path),
        "principal_scope": env["OZMA_MEDIA_PRINCIPAL_SCOPE"],
        "env_file": str(env_path),
    }


def scan_library(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    timeout: float = 120.0,
) -> dict[str, Any]:
    return _scan_library(root, env_file, timeout=timeout)


def _health_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    timeout: float = 5.0,
) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    try:
        root_path, env_path, env = _load_service(root, env_file, require_private=True)
    except ServiceError as exc:
        _check(checks, "config", False, str(exc))
        return {"ok": False, "checks": checks}
    try:
        host = env.get("OZMA_API_HOST", "").strip()
        port = int(env.get("OZMA_API_PORT", "").strip())
        if not _loopback_host(host) or not 1 <= port <= 65535:
            raise ValueError("controller bind is not a valid loopback endpoint")
        login_username = env[LOGIN_USERNAME_ENV]
        login_password = env[LOGIN_PASSWORD_ENV]
        expected_scope = env["OZMA_MEDIA_PRINCIPAL_SCOPE"]
        expected_user_id = env["OZMA_MEDIA_PRINCIPAL_USER_ID"]
    except (KeyError, ValueError) as exc:
        _check(checks, "config", False, f"service environment is incomplete: {exc}")
        return {"ok": False, "checks": checks}

    hls_summary: dict[str, Any] = {"ok": False}
    try:
        hls_root = configured_hls_root(dict(env))
        encoder, gpu_index = configured_hls_video_encoder(dict(env))
        if hls_root is None:
            raise ValueError("OZMA_MEDIA_HLS_ROOT is required.")
        hls_summary = {
            "ok": True, "root_private": True, "video_encoder": encoder,
            "gpu_index": gpu_index, "cpu_fallback_explicit": encoder == "libx264",
        }
        _check(checks, "hls_config", True, f"HLS storage private; encoder {encoder}")
    except ValueError as exc:
        hls_summary["detail"] = str(exc)
        _check(checks, "hls_config", False, str(exc))

    origin = _origin(host, port)
    pid_info = _pid_info(root_path)
    pid = pid_info.get("pid") if _pid_alive(pid_info) else None
    configured_jellyfin = all(env.get(name, "").strip() for name in JELLYFIN_ENV)
    result: dict[str, Any] = {
        "ok": False,
        "checks": checks,
        "origin": origin,
        "env_file": str(env_path),
        "pid": pid,
        "hls": hls_summary,
        "jellyfin": {"configured": configured_jellyfin, "ok": None},
    }
    try:
        with httpx.Client(timeout=timeout, trust_env=False, follow_redirects=False) as client:
            try:
                health = client.get(f"{origin}/health")
            except Exception as exc:  # noqa: BLE001
                _check(checks, "controller_health", False, f"controller health failed: {type(exc).__name__}")
                result["checks"] = checks
                return result
            if health.status_code != 200 or health.json() != {"status": "ok"}:
                _check(checks, "controller_health", False, f"controller /health returned HTTP {health.status_code}")
                result["checks"] = checks
                return result
            _check(checks, "controller_health", True, "controller /health is ok")
            result["controller"] = {"ok": True, "origin": origin}

            try:
                login = client.post(
                    f"{origin}/api/v1/auth/token",
                    json={"username": login_username, "password": login_password},
                )
            except Exception as exc:  # noqa: BLE001
                _check(checks, "controller_auth", False, f"controller login failed: {type(exc).__name__}")
                result["checks"] = checks
                return result
            if login.status_code != 200:
                _check(checks, "controller_auth", False, f"controller login returned HTTP {login.status_code}")
                result["checks"] = checks
                return result
            try:
                login_payload = login.json()
                token = login_payload.get("token")
                user = login_payload.get("user") or {}
            except ValueError:
                login_payload, token, user = {}, None, {}
            if not isinstance(token, str) or not token:
                _check(checks, "controller_auth", False, "controller login returned no JWT")
                result["checks"] = checks
                return result
            user_id = user.get("id") if isinstance(user, dict) else None
            if user_id != expected_user_id:
                _check(checks, "controller_auth", False, "controller login did not resolve to the bound media principal")
                result["checks"] = checks
                return result
            _check(checks, "controller_auth", True, f"named login authenticated as {login_username}")
            headers = {"Authorization": f"Bearer {token}"}
            result["auth"] = {"ok": True, "username": login_username, "user_id": expected_user_id}

            try:
                media_health = client.get(f"{origin}/api/v1/media/health", headers=headers)
            except Exception as exc:  # noqa: BLE001
                _check(checks, "media_router_health", False, f"media health failed: {type(exc).__name__}")
                result["checks"] = checks
                return result
            media_router_summary: dict[str, Any] = {}
            if media_health.status_code != 200:
                _check(checks, "media_router_health", False, f"media health returned HTTP {media_health.status_code}")
            else:
                try:
                    router_body = media_health.json()
                except ValueError:
                    router_body = {}
                if not isinstance(router_body, dict):
                    router_body = {}
                media_router_summary = {
                    "enabled": bool(router_body.get("enabled")),
                    "kodi_enabled": bool(router_body.get("kodi_enabled")),
                    "jellyfin_enabled": bool(router_body.get("jellyfin_enabled")),
                    "jellyfin": {
                        "ok": (router_body.get("jellyfin") or {}).get("ok")
                        if isinstance(router_body.get("jellyfin"), dict) else None,
                    },
                }
                _check(checks, "media_router_health", True, "media router health endpoint responded")
            result["media_router"] = media_router_summary

            try:
                browse = client.get(
                    f"{origin}/api/v1/media/catalog/browse",
                    params={"limit": 100},
                    headers=headers,
                )
            except Exception as exc:  # noqa: BLE001
                _check(checks, "media_catalog", False, f"catalog browse failed: {type(exc).__name__}")
                result["checks"] = checks
                return result
            if browse.status_code != 200:
                _check(checks, "media_catalog", False, f"catalog browse returned HTTP {browse.status_code}")
            else:
                try:
                    catalog_body = browse.json()
                except ValueError:
                    catalog_body = {}
                if not isinstance(catalog_body, dict) or not isinstance(catalog_body.get("items"), list):
                    _check(checks, "media_catalog", False, "catalog browse returned an unexpected body")
                elif catalog_body.get("principal_scope") != expected_scope:
                    _check(checks, "media_catalog", False, "catalog browse principal scope did not match configuration")
                else:
                    _check(
                        checks, "media_catalog", True,
                        f"bound catalog browse returned {len(catalog_body['items'])} item(s)",
                    )
                    result["media_catalog"] = {
                        "ok": True,
                        "principal_scope": expected_scope,
                        "item_count": len(catalog_body["items"]),
                        "snapshot_revision": catalog_body.get("snapshot_revision"),
                    }

            if configured_jellyfin:
                jf_ok = None
                if isinstance(media_router_summary.get("jellyfin"), dict):
                    jf_ok = media_router_summary["jellyfin"].get("ok")
                result["jellyfin"] = {"configured": True, "ok": jf_ok}
                _check(
                    checks, "jellyfin_upstream", jf_ok is True,
                    "Jellyfin upstream is reachable" if jf_ok is True
                    else "configured Jellyfin upstream is unavailable",
                )
            else:
                result["jellyfin"] = {"configured": False, "ok": None}
    except Exception as exc:  # noqa: BLE001 - never include credentials
        _check(checks, "health_request", False, f"health request failed: {type(exc).__name__}")
    result["ok"] = all(item["ok"] for item in checks)
    result["checks"] = checks
    return result


def health_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    timeout: float = 5.0,
) -> dict[str, Any]:
    return _health_service(root, env_file, timeout=timeout)


def _start_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    timeout: float = 45.0,
) -> dict[str, Any]:
    validation = _validate_service(root, env_file)
    if not validation["ok"]:
        return {"ok": False, "checks": validation["checks"], "config": validation.get("config", {})}
    root_path, env_path, _env = _load_service(root, env_file, require_private=True)
    try:
        lock_fd = _acquire_service_operation_lock(root_path, timeout=timeout)
    except ServiceError as exc:
        return {"ok": False, "error": str(exc), "env_file": str(env_path)}
    try:
        locked_root, locked_env_path, locked_env = _load_service(
            root, env_file, require_private=True,
        )
        if locked_root != root_path or locked_env_path != env_path:
            raise ServiceError(
                "Service root changed while acquiring the operation lock; refusing to launch."
            )
        return _start_service_locked(
            locked_root, locked_env_path, locked_env, timeout=timeout,
        )
    finally:
        _release_service_owner_lock(lock_fd)


def _start_service_locked(
    root_path: Path,
    env_path: Path,
    env: Mapping[str, str],
    *,
    timeout: float,
) -> dict[str, Any]:
    host = env["OZMA_API_HOST"].strip()
    port = int(env["OZMA_API_PORT"].strip())
    origin = _origin(host, port)
    existing_pid = _pid_info(root_path)
    if _pid_alive(existing_pid):
        health = _health_service(root_path, env_path)
        return {
            "ok": health["ok"],
            "already_running": True,
            "running": True,
            "pid": existing_pid.get("pid"),
            "origin": origin,
            "env_file": str(env_path),
            "health": health,
            "log": str(_service_paths(root_path)["log"]),
        }
    try:
        _check_service_owner_lock_available(root_path)
    except ServiceError as exc:
        return {
            "ok": False,
            "error": str(exc),
            "origin": origin,
            "env_file": str(env_path),
        }
    if existing_pid is not None:
        _remove_pid_file(
            root_path,
            expected_pid=existing_pid.get("pid") if isinstance(existing_pid.get("pid"), int) else None,
            expected_marker=(
                existing_pid.get("marker")
                if isinstance(existing_pid.get("marker"), str)
                else None
            ),
        )
    available, detail = _free_port(host, port)
    if not available:
        return {"ok": False, "error": detail, "origin": origin, "env_file": str(env_path)}

    log_path = _service_paths(root_path)["log"]
    flags = os.O_WRONLY | os.O_CREAT | os.O_APPEND | getattr(os, "O_NOFOLLOW", 0)
    try:
        log_fd = os.open(log_path, flags, 0o600)
        os.fchmod(log_fd, 0o600)
    except OSError as exc:
        return {"ok": False, "error": f"controller log could not be opened safely: {exc}", "env_file": str(env_path)}
    marker = secrets.token_hex(16)
    script = Path(__file__).resolve()
    command = [
        sys.executable, str(script), "run", "--env-file", str(env_path),
    ]
    child_env = _base_tool_env(root_path, {})
    child_env["OZMA_MEDIA_SERVICE_PID_MARKER"] = marker
    try:
        process = subprocess.Popen(
            command, cwd=REPO_ROOT, env=child_env,
            stdin=subprocess.DEVNULL, stdout=log_fd, stderr=subprocess.STDOUT,
            start_new_session=True, close_fds=True,
        )
    except OSError as exc:
        os.close(log_fd)
        return {"ok": False, "error": f"controller could not start: {exc}", "env_file": str(env_path)}
    finally:
        try:
            os.close(log_fd)
        except OSError:
            pass
    _SPAWNED_PROCESSES[process.pid] = process
    pid_payload = {
        "pid": process.pid,
        "marker": marker,
        "entrypoint": str(script),
        "env_file": str(env_path),
        "host": host,
        "port": port,
        "started_at": _utc_now(),
    }
    write_private_file(_service_paths(root_path)["pid"], json.dumps(pid_payload, sort_keys=True).encode("utf-8"))
    deadline = time.monotonic() + timeout
    last_health: dict[str, Any] = {"ok": False}
    while time.monotonic() < deadline:
        if process.poll() is not None:
            _SPAWNED_PROCESSES.pop(process.pid, None)
            _remove_pid_file(
                root_path, expected_pid=process.pid, expected_marker=marker,
            )
            return {
                "ok": False,
                "error": f"controller exited during startup with status {process.returncode}",
                "origin": origin,
                "env_file": str(env_path),
                "log": str(log_path),
            }
        last_health = _health_service(root_path, env_path, timeout=min(3.0, max(0.5, deadline - time.monotonic())))
        if last_health.get("ok"):
            guidance = _restart_guidance(root_path, env_path)
            return {
                "ok": True,
                "running": True,
                "pid": process.pid,
                "origin": origin,
                "env_file": str(env_path),
                "log": str(log_path),
                "health": last_health,
                "restart_guidance": guidance["restart_guidance"],
            }
        time.sleep(0.25)
    try:
        os.kill(process.pid, signal.SIGTERM)
        process.wait(timeout=10)
    except (OSError, subprocess.TimeoutExpired):
        try:
            os.kill(process.pid, signal.SIGKILL)
        except OSError:
            pass
        try:
            process.wait(timeout=3)
        except (OSError, subprocess.TimeoutExpired):
            pass
    _SPAWNED_PROCESSES.pop(process.pid, None)
    _remove_pid_file(
        root_path, expected_pid=process.pid, expected_marker=marker,
    )
    return {
        "ok": False,
        "error": "controller did not pass authenticated health checks before timeout",
        "origin": origin,
        "env_file": str(env_path),
        "log": str(log_path),
        "health": last_health,
    }


def start_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    timeout: float = 45.0,
) -> dict[str, Any]:
    return _start_service(root, env_file, timeout=timeout)


def _stop_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    timeout: float = 10.0,
) -> dict[str, Any]:
    root_path, env_path, _env = _load_service(root, env_file, require_private=True)
    try:
        lock_fd = _acquire_service_operation_lock(root_path, timeout=timeout)
    except ServiceError as exc:
        return {"ok": False, "error": str(exc), "env_file": str(env_path)}
    try:
        locked_root, locked_env_path, _locked_env = _load_service(
            root, env_file, require_private=True,
        )
        if locked_root != root_path or locked_env_path != env_path:
            raise ServiceError(
                "Service root changed while acquiring the operation lock; refusing to stop."
            )
        return _stop_service_locked(
            locked_root, locked_env_path, timeout=timeout,
        )
    finally:
        _release_service_owner_lock(lock_fd)


def _stop_service_locked(
    root_path: Path,
    env_path: Path,
    *,
    timeout: float,
) -> dict[str, Any]:
    pid_info = _pid_info(root_path)
    if pid_info is None:
        return {"ok": True, "stopped": False, "detail": "no managed controller process is recorded", "env_file": str(env_path)}
    pid = pid_info.get("pid")
    pid_marker = pid_info.get("marker") if isinstance(pid_info.get("marker"), str) else None
    expected_pid = pid if isinstance(pid, int) else None
    spawned = _SPAWNED_PROCESSES.get(pid) if isinstance(pid, int) else None
    if spawned is not None and spawned.poll() is not None:
        _SPAWNED_PROCESSES.pop(pid, None)  # type: ignore[arg-type]
        spawned = None
    if not _pid_alive(pid_info) and spawned is None:
        _remove_pid_file(
            root_path, expected_pid=expected_pid, expected_marker=pid_marker,
        )
        return {
            "ok": True, "stopped": False,
            "detail": "stale PID file removed without signalling any process",
            "env_file": str(env_path),
        }
    assert isinstance(pid, int)

    def _has_exited() -> bool:
        if spawned is not None:
            return spawned.poll() is not None
        if _process_is_zombie(pid):
            return True
        try:
            os.kill(pid, 0)
        except OSError:
            return True
        return False

    try:
        os.kill(pid, signal.SIGTERM)
    except OSError as exc:
        _remove_pid_file(
            root_path, expected_pid=expected_pid, expected_marker=pid_marker,
        )
        _SPAWNED_PROCESSES.pop(pid, None)
        return {"ok": True, "stopped": False, "detail": f"process already exited: {exc.strerror or type(exc).__name__}", "env_file": str(env_path)}
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline and not _has_exited():
        time.sleep(0.1)
    if not _has_exited():
        try:
            os.kill(pid, signal.SIGKILL)
        except OSError:
            pass
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline and not _has_exited():
            time.sleep(0.1)
    if spawned is not None:
        try:
            spawned.wait(timeout=1)
        except (OSError, subprocess.TimeoutExpired):
            pass
        _SPAWNED_PROCESSES.pop(pid, None)
    _remove_pid_file(
        root_path, expected_pid=expected_pid, expected_marker=pid_marker,
    )
    return {"ok": True, "stopped": True, "pid": pid, "env_file": str(env_path)}


def stop_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    timeout: float = 10.0,
) -> dict[str, Any]:
    return _stop_service(root, env_file, timeout=timeout)


def _restart_guidance(root_path: Path, env_path: Path) -> dict[str, Any]:
    script = REPO_ROOT / "scripts" / "ozma_media_service.py"
    restore_tool = REPO_ROOT / "scripts" / "media_migration_restore.py"
    common = f"--root {root_path} --env-file {env_path}"
    stop_cmd = f"{sys.executable} {script} stop {common}"
    restart_cmd = f"{sys.executable} {script} restart {common}"
    health_cmd = f"{sys.executable} {script} health {common}"
    restore_cmd = (
        f"{sys.executable} {restore_tool} <backup.sqlite> "
        f"{root_path / 'state' / 'media-index.restored.sqlite'}"
    )
    guidance = [
        f"Stop the service before replacing or restoring its index: {stop_cmd} "
        "(or systemctl stop ozma-media-controller.service).",
        f"Restore the snapshot to a new path (never overwrite the live index in place): {restore_cmd}.",
        f"Update OZMA_MEDIA_INDEX_PATH in {env_path} to the restored path, keeping the file mode 0600.",
        f"Restart the service: {restart_cmd} (or systemctl restart ozma-media-controller.service).",
        f"Verify authenticated health and the bound catalog: {health_cmd}.",
        "Backups contain the media index metadata (catalog, offers, grants, progress, HLS sessions) "
        "and optional config copy; they do not include source media bytes or regenerable HLS packages.",
    ]
    return {
        "restart_guidance": guidance,
        "stop_command": stop_cmd,
        "restart_command": restart_cmd,
        "health_command": health_cmd,
        "restore_command": restore_cmd,
    }


def _backup_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    output_dir: str | Path | None = None,
    include_config: bool = False,
) -> dict[str, Any]:
    root_path, env_path, env = _load_service(root, env_file, require_private=True)
    validation = _validate_service(root_path, env_path)
    if not validation["ok"]:
        return {"ok": False, "checks": validation["checks"], "config": validation.get("config", {})}
    index_path = _lexical_abs(env["OZMA_MEDIA_INDEX_PATH"], "OZMA_MEDIA_INDEX_PATH")
    if not index_path.exists():
        raise ServiceError("Media index does not exist yet; run scan or start the service first.")
    _require_private_file(index_path, "Media index")
    backup_dir = (
        _lexical_abs(output_dir, "--output-dir") if output_dir is not None
        else _service_paths(root_path)["backups"]
    )
    _reject_live_path(backup_dir, "backup directory")
    _ensure_dir(backup_dir, tighten=True)
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    destination = backup_dir / f"media-index-{stamp}.sqlite"
    suffix = 1
    while destination.exists() or destination.is_symlink():
        destination = backup_dir / f"media-index-{stamp}-{suffix}.sqlite"
        suffix += 1
    backup_path = MediaIndex(index_path).backup(destination)
    ok, detail = _private_file_check(backup_path)
    if not ok:
        raise ServiceError(f"Backup snapshot is unsafe: {detail}")
    config_backup = None
    if include_config:
        config_backup = backup_dir / f"media.env-{stamp}.bak"
        if config_backup.exists() or config_backup.is_symlink():
            raise ServiceError("Config backup destination already exists.")
        _write_private_atomic_nofollow(config_backup, env_path.read_bytes())
    guidance = _restart_guidance(root_path, env_path)
    return {
        "ok": True,
        "backup": str(backup_path),
        "backup_mode": f"{stat.S_IMODE(backup_path.stat().st_mode):04o}",
        "size_bytes": backup_path.stat().st_size,
        "index": str(index_path),
        "env_file": str(env_path),
        "config_backup": str(config_backup) if config_backup is not None else None,
        "restart_guidance": guidance["restart_guidance"],
        "commands": {
            "stop": guidance["stop_command"],
            "restore": guidance["restore_command"],
            "restart": guidance["restart_command"],
            "health": guidance["health_command"],
        },
    }


def backup_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    output_dir: str | Path | None = None,
    include_config: bool = False,
) -> dict[str, Any]:
    return _backup_service(root, env_file, output_dir=output_dir, include_config=include_config)


def _restart_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    timeout: float = 45.0,
) -> dict[str, Any]:
    root_path, env_path, _env = _load_service(root, env_file, require_private=True)
    try:
        lock_fd = _acquire_service_operation_lock(root_path, timeout=timeout)
    except ServiceError as exc:
        return {"ok": False, "error": str(exc), "env_file": str(env_path)}
    try:
        locked_root, locked_env_path, _locked_env = _load_service(
            root, env_file, require_private=True,
        )
        if locked_root != root_path or locked_env_path != env_path:
            raise ServiceError(
                "Service root changed while acquiring the operation lock; refusing to restart."
            )
        stopped = _stop_service_locked(
            locked_root, locked_env_path, timeout=10.0,
        )
        if not stopped.get("ok"):
            return stopped
        validation = _validate_service(root, env_file)
        if not validation["ok"]:
            return {
                "ok": False,
                "checks": validation["checks"],
                "config": validation.get("config", {}),
            }
        reloaded_root, reloaded_env_path, reloaded_env = _load_service(
            root, env_file, require_private=True,
        )
        if reloaded_root != locked_root or reloaded_env_path != locked_env_path:
            raise ServiceError(
                "Service root changed while acquiring the operation lock; refusing to restart."
            )
        started = _start_service_locked(
            reloaded_root, reloaded_env_path, reloaded_env, timeout=timeout,
        )
        if started.get("ok"):
            started["restarted"] = True
            started["previous_stop"] = stopped
        return started
    finally:
        _release_service_owner_lock(lock_fd)


def restart_service(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
    *,
    timeout: float = 45.0,
) -> dict[str, Any]:
    return _restart_service(root, env_file, timeout=timeout)


def _run_foreground(
    root: str | Path | None = None,
    env_file: str | Path | None = None,
) -> int:
    root_path, env_path, _env = _load_service(root, env_file, require_private=True)
    with _service_owner_lock(root_path) as lock_fd:
        validation = _validate_service(root, env_file)
        if not validation["ok"]:
            print(json.dumps(validation, sort_keys=True), file=sys.stderr)
            return 1
        locked_root, locked_env_path, env = _load_service(
            root, env_file, require_private=True,
        )
        if locked_root != root_path or locked_env_path != env_path:
            raise ServiceError(
                "Service root changed while acquiring the single-owner lock; refusing to launch."
            )
        _verify_private_service_root_fd(lock_fd, locked_root)
        _serve_media_controller(locked_root, env)
        return 0


def _reject_secret_cli_options(argv: list[str]) -> None:
    for token in argv:
        name = token.split("=", 1)[0]
        if name == "--password" or (
            name.startswith("--")
            and "api-key" in name
            and not name.endswith(("-file", "-stdin"))
        ):
            raise ServiceError(
                "Secret CLI options are not accepted; use --password-file/--password-stdin "
                "or --jellyfin-api-key-file/--jellyfin-api-key-stdin."
            )


def _add_common_options(parser: argparse.ArgumentParser, *, suppress_defaults: bool = False) -> None:
    default = argparse.SUPPRESS if suppress_defaults else None
    parser.add_argument("--root", default=default, help="isolated service state root")
    parser.add_argument("--env-file", default=default, help="service environment file")


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    _add_common_options(parser)
    sub = parser.add_subparsers(dest="command", required=True)

    setup = sub.add_parser("setup", help="create an isolated private local service")
    _add_common_options(setup, suppress_defaults=True)
    setup.add_argument("--host", default=DEFAULT_HOST)
    setup.add_argument("--port", type=int, default=DEFAULT_PORT)
    setup.add_argument("--scope", default=DEFAULT_SCOPE)
    setup.add_argument("--username", default=None)
    setup.add_argument("--password-file", default=None, help="private 0600 file containing the owner password")
    setup.add_argument("--password-stdin", action="store_true", help="read the owner password from stdin")
    setup.add_argument("--jellyfin-url", default=None)
    setup.add_argument("--jellyfin-api-key-file", default=None, help="private 0600 file containing the Jellyfin viewer API key")
    setup.add_argument("--jellyfin-api-key-stdin", action="store_true", help="read the Jellyfin viewer API key from stdin")
    setup.add_argument("--jellyfin-user-id", default=None)
    setup.add_argument("--jellyfin-page-size", type=int, default=None)
    setup.add_argument("--jellyfin-compat", action="store_true")
    setup.add_argument("--jellyfin-compat-db", default=None)
    setup.add_argument("--jellyfin-compat-server-name", default="Ozma")
    setup.add_argument(
        "--shared-playback", action="store_true",
        help="enable the private shared SQLite playback owner store under state/",
    )
    setup.add_argument("--hls-encoder", default=DEFAULT_ENCODER)
    setup.add_argument("--gpu-index", type=int, default=None)
    setup.add_argument("--force", action="store_true")

    for name in ("validate", "preflight"):
        cmd = sub.add_parser(name, help="validate configuration or run runtime preflight")
        _add_common_options(cmd, suppress_defaults=True)
        if name == "preflight":
            cmd.add_argument("--skip-upstream", action="store_true")
            cmd.add_argument("--timeout", type=float, default=5.0)

    scan = sub.add_parser("scan", help="register the native library using the existing scanning tool")
    _add_common_options(scan, suppress_defaults=True)
    scan.add_argument("--timeout", type=float, default=120.0)

    start = sub.add_parser("start", help="start the authenticated Python controller in the background")
    _add_common_options(start, suppress_defaults=True)
    start.add_argument("--timeout", type=float, default=45.0)

    run_cmd = sub.add_parser("run", help="validate and exec the authenticated Python controller in the foreground")
    _add_common_options(run_cmd, suppress_defaults=True)

    restart = sub.add_parser("restart", help="restart the managed local controller")
    _add_common_options(restart, suppress_defaults=True)
    restart.add_argument("--timeout", type=float, default=45.0)

    stop = sub.add_parser("stop", help="stop only the controller recorded in this root's PID file")
    _add_common_options(stop, suppress_defaults=True)
    stop.add_argument("--timeout", type=float, default=10.0)

    health = sub.add_parser("health", help="check controller, authentication and bound media catalog")
    _add_common_options(health, suppress_defaults=True)
    health.add_argument("--timeout", type=float, default=5.0)

    backup = sub.add_parser("backup", help="create a private consistent media index backup")
    _add_common_options(backup, suppress_defaults=True)
    backup.add_argument("--output-dir", default=None)
    backup.add_argument("--include-config", action="store_true")
    return parser


def main(argv: list[str] | None = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    try:
        _reject_secret_cli_options(raw_argv)
    except ServiceError as exc:
        print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True), file=sys.stderr)
        return 2
    parser = _build_parser()
    args = parser.parse_args(raw_argv)
    root = getattr(args, "root", None)
    env_file = getattr(args, "env_file", None)
    try:
        if args.command == "setup":
            if root is None:
                raise ServiceError("setup requires --root (or --env-file with an existing root).")
            if args.password_file and args.password_stdin:
                raise ServiceError("Use only one of --password-file or --password-stdin.")
            if args.jellyfin_api_key_file and args.jellyfin_api_key_stdin:
                raise ServiceError(
                    "Use only one of --jellyfin-api-key-file or --jellyfin-api-key-stdin."
                )
            if args.password_stdin and args.jellyfin_api_key_stdin:
                raise ServiceError("Read at most one secret from stdin.")
            password = (
                _read_secret_file(args.password_file, "--password-file")
                if args.password_file
                else _read_secret_stdin("--password-stdin") if args.password_stdin else None
            )
            jellyfin_api_key = (
                _read_secret_file(args.jellyfin_api_key_file, "--jellyfin-api-key-file")
                if args.jellyfin_api_key_file
                else _read_secret_stdin("--jellyfin-api-key-stdin")
                if args.jellyfin_api_key_stdin else None
            )
            result = _setup_service(
                root, env_file=env_file, host=args.host, port=args.port,
                scope=args.scope, username=args.username, password=password,
                jellyfin_url=args.jellyfin_url, jellyfin_api_key=jellyfin_api_key,
                jellyfin_user_id=args.jellyfin_user_id,
                jellyfin_page_size=args.jellyfin_page_size,
                jellyfin_compat=args.jellyfin_compat,
                jellyfin_compat_db=args.jellyfin_compat_db,
                jellyfin_compat_server_name=args.jellyfin_compat_server_name,
                shared_playback=args.shared_playback,
                hls_encoder=args.hls_encoder, gpu_index=args.gpu_index,
                force=args.force,
            )
        elif args.command == "validate":
            result = _validate_service(root, env_file)
        elif args.command == "preflight":
            result = _preflight_service(
                root, env_file, skip_upstream=args.skip_upstream, timeout=args.timeout,
            )
        elif args.command == "scan":
            result = _scan_library(root, env_file, timeout=args.timeout)
        elif args.command == "start":
            result = _start_service(root, env_file, timeout=args.timeout)
        elif args.command == "run":
            return _run_foreground(root, env_file)
        elif args.command == "restart":
            result = _restart_service(root, env_file, timeout=args.timeout)
        elif args.command == "stop":
            result = _stop_service(root, env_file, timeout=args.timeout)
        elif args.command == "health":
            result = _health_service(root, env_file, timeout=args.timeout)
        elif args.command == "backup":
            result = _backup_service(
                root, env_file, output_dir=args.output_dir,
                include_config=args.include_config,
            )
        else:
            parser.error("unknown command")
            return 2
    except (ServiceError, ValueError, CatalogError, OSError) as exc:
        print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True), file=sys.stderr)
        return 2
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0 if result.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
