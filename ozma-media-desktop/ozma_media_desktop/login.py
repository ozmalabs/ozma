# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Concise login helper for the Ozma media desktop.

Prompts for the owner password with :func:`getpass.getpass`, authenticates
against ``POST /api/v1/auth/token`` and stores the returned bearer token in a
new private token file (mode 0600, never overwriting an existing path).

Security properties:
  * plaintext HTTP is accepted only for explicit loopback hosts; every other
    origin must use HTTPS with the standard verified TLS context;
  * redirects are never followed (``http.client`` is used directly and any
    3xx response is rejected);
  * environment proxies are ignored and connections go directly to the
    configured origin;
  * the password and token are never printed, logged, placed in argv, or
    included in exception messages;
  * the token file is created exclusively (``O_EXCL`` + ``O_NOFOLLOW``) with
    mode 0600, so an existing file, directory or symlink is never replaced.
"""
from __future__ import annotations

import getpass
import http.client
import json
import os
from pathlib import Path
import ssl
import sys
from urllib.parse import urlsplit

from .native_process import (
    NativeConfigError,
    is_loopback_host,
    validate_base_url,
)

LOGIN_PATH = "/api/v1/auth/token"
DEFAULT_USERNAME = "media-owner"
DEFAULT_TIMEOUT = 10.0
MAX_RESPONSE_BYTES = 64 * 1024
MAX_TOKEN_LENGTH = 16 * 1024


class LoginError(RuntimeError):
    """Login or private token-file creation failed (never contains secrets)."""


def validate_login_origin(base_url: str) -> str:
    try:
        validate_base_url(base_url)
    except NativeConfigError as exc:
        raise LoginError(str(exc)) from exc
    raw = base_url.strip()
    parts = urlsplit(raw)
    if parts.scheme == "http" and not is_loopback_host(parts.hostname):
        raise LoginError(
            "plaintext http login is only allowed for loopback hosts; use a verified https:// origin"
        )
    return f"{parts.scheme}://{parts.netloc}"


def _validate_username(username: str) -> str:
    if not isinstance(username, str):
        raise LoginError("username is required")
    value = username.strip()
    if not value or len(value) > 256:
        raise LoginError("username must be 1 to 256 characters")
    if any(ord(ch) < 32 or ord(ch) == 127 for ch in value):
        raise LoginError("username must not contain control characters")
    return value


def _validate_password(password: str) -> str:
    if not isinstance(password, str) or not password:
        raise LoginError("password is required")
    if len(password) > 4096:
        raise LoginError("password is too long")
    return password


def _validate_token(token: object) -> str:
    if not isinstance(token, str) or not token:
        raise LoginError("login response did not include a bearer token")
    if len(token) > MAX_TOKEN_LENGTH:
        raise LoginError("login response token is too large")
    if any(ch.isspace() or ord(ch) < 32 or ord(ch) == 127 for ch in token):
        raise LoginError("login response token contains unsafe characters")
    return token


def request_login_token(
    base_url: str,
    username: str,
    password: str,
    *,
    timeout: float = DEFAULT_TIMEOUT,
) -> str:
    """Authenticate and return the bearer token without printing or storing it."""
    origin = validate_login_origin(base_url)
    username = _validate_username(username)
    password = _validate_password(password)
    if isinstance(timeout, bool) or not isinstance(timeout, (int, float)) or not 1.0 <= timeout <= 60.0:
        raise LoginError("login timeout must be between 1 and 60 seconds")
    parts = urlsplit(origin)
    host = parts.hostname
    if not host:
        raise LoginError("controller URL has no host")
    port = parts.port or (443 if parts.scheme == "https" else 80)
    payload = json.dumps({"username": username, "password": password}).encode("utf-8")
    headers = {
        "Accept": "application/json",
        "Content-Type": "application/json",
        "Content-Length": str(len(payload)),
        "User-Agent": "ozma-media-desktop/0.1",
    }

    connection: http.client.HTTPConnection
    if parts.scheme == "https":
        context = ssl.create_default_context()
        connection = http.client.HTTPSConnection(
            host, port, timeout=float(timeout), context=context
        )
    else:
        if not is_loopback_host(host):
            raise LoginError("plaintext http login is only allowed for loopback hosts")
        connection = http.client.HTTPConnection(host, port, timeout=float(timeout))

    try:
        connection.request("POST", LOGIN_PATH, body=payload, headers=headers)
        response = connection.getresponse()
        status = response.status
        raw = response.read(MAX_RESPONSE_BYTES + 1)
    except (OSError, http.client.HTTPException, ssl.SSLError) as exc:
        raise LoginError(f"login request failed: {type(exc).__name__}") from exc
    finally:
        try:
            connection.close()
        except OSError:
            pass
        payload = b""
        password = ""

    if 300 <= status < 400:
        raise LoginError(
            f"login endpoint returned redirect HTTP {status}; redirects are not followed"
        )
    if status != 200:
        raise LoginError(f"login failed with HTTP {status}")
    if len(raw) > MAX_RESPONSE_BYTES:
        raise LoginError("login response is too large")
    try:
        body = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as exc:
        raise LoginError("login response was not valid JSON") from exc
    if not isinstance(body, dict):
        raise LoginError("login response was not a JSON object")
    return _validate_token(body.get("token"))


def _expand_token_path(token_out: str | Path) -> Path:
    if not isinstance(token_out, (str, Path)) or not str(token_out).strip():
        raise LoginError("a new token output path is required (--token-out PATH)")
    text = os.path.expanduser(str(token_out))
    if any(ord(ch) < 32 or ord(ch) == 127 for ch in text):
        raise LoginError("token output path contains control characters")
    return Path(os.path.abspath(text))


def ensure_token_destination_available(token_out: str | Path) -> Path:
    """Fail before prompting/logging in if the token destination already exists."""
    path = _expand_token_path(token_out)
    if os.path.lexists(path):
        raise LoginError(f"refusing to overwrite existing token file {path}")
    parent = path.parent
    if os.path.lexists(parent) and not os.path.isdir(parent):
        raise LoginError(f"token output directory is not a directory: {parent}")
    return path


def create_private_token_file(token_out: str | Path, token: str) -> Path:
    """Create a brand-new mode-0600 token file without overwriting anything."""
    token = _validate_token(token)
    path = ensure_token_destination_available(token_out)
    parent = path.parent
    try:
        if not parent.exists():
            os.makedirs(parent, mode=0o700, exist_ok=True)
    except OSError as exc:
        raise LoginError(f"cannot create token output directory {parent}: {exc.strerror or type(exc).__name__}") from exc
    if not parent.is_dir():
        raise LoginError(f"token output directory is not a directory: {parent}")
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags, 0o600)
    except FileExistsError as exc:
        raise LoginError(f"refusing to overwrite existing token file {path}") from exc
    except OSError as exc:
        if exc.errno in (getattr(os, "EEXIST", 17), getattr(os, "ELOOP", 40)):
            raise LoginError(f"refusing to overwrite existing token file {path}") from exc
        raise LoginError(f"cannot create token file {path}: {exc.strerror or type(exc).__name__}") from exc
    try:
        os.fchmod(fd, 0o600)
        data = (token + "\n").encode("utf-8")
        view = memoryview(data)
        while view:
            written = os.write(fd, view)
            if written <= 0:
                raise OSError("short write")
            view = view[written:]
        os.fsync(fd)
    except OSError as exc:
        try:
            os.close(fd)
        except OSError:
            pass
        try:
            os.unlink(path)
        except OSError:
            pass
        raise LoginError(f"cannot write token file {path}: {exc.strerror or type(exc).__name__}") from exc
    else:
        os.close(fd)
    try:
        info = os.lstat(path)
        if (info.st_mode & 0o077) != 0:
            os.chmod(path, 0o600)
    except OSError:
        pass
    return path


def login_and_store(
    base_url: str,
    username: str,
    password: str,
    token_out: str | Path,
    *,
    timeout: float = DEFAULT_TIMEOUT,
) -> dict[str, str]:
    """Authenticate and write a new private token file; returns non-secret metadata."""
    ensure_token_destination_available(token_out)
    origin = validate_login_origin(base_url)
    username = _validate_username(username)
    token = request_login_token(origin, username, password, timeout=timeout)
    path = create_private_token_file(token_out, token)
    return {
        "token_file": str(path),
        "mode": "0600",
        "username": username,
        "origin": origin,
    }


def login_prompt(
    base_url: str,
    username: str,
    token_out: str | Path,
    *,
    password_reader=None,
    timeout: float = DEFAULT_TIMEOUT,
) -> dict[str, str]:
    """Prompt for the password with getpass and write a fresh token file."""
    ensure_token_destination_available(token_out)
    origin = validate_login_origin(base_url)
    username = _validate_username(username)
    reader = password_reader if password_reader is not None else getpass.getpass
    try:
        password = reader("Ozma media password: ")
    except (EOFError, KeyboardInterrupt) as exc:
        raise LoginError("login cancelled") from exc
    if not isinstance(password, str) or not password:
        raise LoginError("password is required")
    return login_and_store(origin, username, password, token_out, timeout=timeout)


__all__ = [
    "DEFAULT_USERNAME",
    "LoginError",
    "create_private_token_file",
    "ensure_token_destination_available",
    "login_and_store",
    "login_prompt",
    "request_login_token",
    "validate_login_origin",
]
