"""Scoped catalog and playback slice of Jellyfin API compatibility.

The profile uses Ozma named-user credentials and issues revocable opaque
MediaBrowser tokens. It exposes server discovery, the authenticated user
handshake, a viewer-scoped catalog projection, direct playback, and negotiated
HLS transcoding from a freshly authorized local offer. Provider progress
writeback is not implemented here.
"""

from __future__ import annotations

import asyncio
import hashlib
import json
import mimetypes
import os
import re
import secrets
import sqlite3
import stat
import time
import uuid
from collections.abc import Iterator
from contextlib import closing, contextmanager
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any
from urllib.parse import quote

from fastapi import APIRouter, HTTPException, Request, Response
from fastapi.responses import StreamingResponse
from pydantic import BaseModel, ConfigDict, Field


class JellyfinLoginRequest(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="forbid", strict=True)

    username: str = Field(alias="Username", min_length=1, max_length=128)
    password: str = Field(alias="Pw", min_length=1, max_length=512)


class JellyfinPlaybackInfoRequest(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="allow")

    user_id: str | None = Field(default=None, alias="UserId", max_length=64)
    device_profile: dict[str, Any] = Field(alias="DeviceProfile")
    media_source_id: str | None = Field(default=None, alias="MediaSourceId", max_length=256)
    enable_direct_play: bool = Field(default=True, alias="EnableDirectPlay")
    enable_transcoding: bool = Field(default=True, alias="EnableTranscoding")


class JellyfinSessionEvent(BaseModel):
    model_config = ConfigDict(populate_by_name=True, extra="allow", strict=True)

    item_id: str = Field(alias="ItemId", min_length=1, max_length=64)
    play_session_id: str = Field(alias="PlaySessionId", min_length=1, max_length=64)
    position_ticks: int | None = Field(default=None, alias="PositionTicks", ge=0, le=10**14)
    is_paused: bool | None = Field(default=None, alias="IsPaused")


class PlaybackSessionLimitError(RuntimeError):
    """Raised when a viewer already has the maximum active session count."""


class PlaybackTicketLimitError(RuntimeError):
    """Raised when a viewer already has the maximum unexpired stream ticket count."""


class CompatibilityTokenLimitError(RuntimeError):
    """Raised when a viewer already has the maximum number of active tokens."""


class JellyfinCompatibilityRuntime:
    """Durable MediaBrowser token and server identity state."""

    MAX_ACTIVE_SESSIONS_PER_USER = 32
    MAX_ACTIVE_STREAM_TICKETS_PER_USER = 256
    MAX_ACTIVE_STREAM_TICKETS_TOTAL = 4096
    MAX_ACTIVE_TOKENS_PER_USER = 64
    SESSION_IDLE_TTL_SECONDS = 12 * 60 * 60
    STOPPED_SESSION_RETENTION_SECONDS = 30 * 24 * 60 * 60

    def __init__(
        self,
        *,
        user_manager: Any,
        database_path: str | Path,
        server_name: str = "Ozma",
        token_ttl_seconds: int = 12 * 60 * 60,
    ) -> None:
        self.user_manager = user_manager
        self.database_path = Path(database_path).expanduser()
        if not self.database_path.is_absolute():
            raise ValueError("Jellyfin compatibility database path must be absolute.")
        if self.database_path.is_symlink():
            raise ValueError("Jellyfin compatibility database must not be a symlink.")
        if not 60 <= token_ttl_seconds <= 30 * 24 * 60 * 60:
            raise ValueError("Jellyfin compatibility token lifetime is outside its bound.")
        if not server_name or len(server_name) > 128:
            raise ValueError("Jellyfin compatibility server name is invalid.")
        self.server_name = server_name
        self.token_ttl_seconds = token_ttl_seconds
        self._initialize()

    @contextmanager
    def _connect(self) -> Iterator[sqlite3.Connection]:
        # SQLite's context manager ends the transaction but leaves the handle open.
        with closing(sqlite3.connect(self.database_path, timeout=5)) as connection:
            connection.row_factory = sqlite3.Row
            connection.execute("PRAGMA busy_timeout=5000")
            with connection:
                yield connection

    def _initialize(self) -> None:
        self.database_path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            fd = os.open(
                self.database_path,
                os.O_CREAT | os.O_EXCL | os.O_RDWR | getattr(os, "O_NOFOLLOW", 0),
                0o600,
            )
        except FileExistsError:
            info = self.database_path.lstat()
            if not stat.S_ISREG(info.st_mode) or stat.S_IMODE(info.st_mode) & 0o077:
                raise ValueError("Jellyfin compatibility database must be a private regular file.")
        else:
            os.close(fd)
        with self._connect() as connection:
            connection.execute("PRAGMA journal_mode=WAL")
            connection.execute("""
                CREATE TABLE IF NOT EXISTS compat_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                )
            """)
            connection.execute("""
                CREATE TABLE IF NOT EXISTS compat_tokens (
                    token_hash TEXT PRIMARY KEY,
                    user_id TEXT NOT NULL,
                    expires_at INTEGER NOT NULL,
                    revoked_at INTEGER
                )
            """)
            connection.execute(
                "CREATE INDEX IF NOT EXISTS compat_tokens_expiry ON compat_tokens(expires_at)"
            )
            connection.execute("""
                CREATE TABLE IF NOT EXISTS compat_item_ids (
                    compat_id TEXT PRIMARY KEY,
                    user_id TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    provider TEXT NOT NULL,
                    provider_item_id TEXT NOT NULL,
                    UNIQUE(user_id, principal_scope, provider, provider_item_id)
                )
            """)
            connection.execute("""
                CREATE TABLE IF NOT EXISTS compat_stream_tickets (
                    ticket_hash TEXT PRIMARY KEY,
                    token_hash TEXT NOT NULL,
                    user_id TEXT NOT NULL,
                    item_id TEXT NOT NULL,
                    offer_id TEXT NOT NULL,
                    grant_id TEXT NOT NULL,
                    expires_at INTEGER NOT NULL,
                    revoked_at INTEGER
                )
            """)
            connection.execute(
                "CREATE INDEX IF NOT EXISTS compat_stream_tickets_expiry "
                "ON compat_stream_tickets(expires_at)"
            )
            connection.execute("""
                CREATE TABLE IF NOT EXISTS compat_sessions (
                    session_id TEXT PRIMARY KEY,
                    token_hash TEXT NOT NULL,
                    user_id TEXT NOT NULL,
                    item_id TEXT NOT NULL,
                    offer_id TEXT NOT NULL,
                    grant_id TEXT NOT NULL,
                    device_id TEXT NOT NULL,
                    device_name TEXT NOT NULL,
                    started_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    position_ticks INTEGER NOT NULL DEFAULT 0,
                    duration_ticks INTEGER,
                    is_paused INTEGER NOT NULL DEFAULT 0,
                    state TEXT NOT NULL CHECK(state IN ('created','playing','stopped')),
                    stopped_at INTEGER
                )
            """)
            connection.execute(
                "CREATE INDEX IF NOT EXISTS compat_sessions_user_state "
                "ON compat_sessions(user_id,state,updated_at)"
            )
            connection.execute("""
                CREATE TABLE IF NOT EXISTS compat_session_hls (
                    play_session_id TEXT PRIMARY KEY,
                    hls_session_id TEXT NOT NULL UNIQUE
                )
            """)
            connection.execute(
                "INSERT OR IGNORE INTO compat_meta(key,value) VALUES('server_id',?)",
                (str(uuid.uuid4()),),
            )
        os.chmod(self.database_path, 0o600)

    @property
    def server_id(self) -> str:
        with self._connect() as connection:
            row = connection.execute(
                "SELECT value FROM compat_meta WHERE key='server_id'"
            ).fetchone()
        if row is None:
            raise RuntimeError("Jellyfin compatibility server identity is unavailable.")
        return str(row[0])

    def authenticate(self, username: str, password: str) -> tuple[str, Any] | None:
        user = self.user_manager.authenticate(username, password)
        if user is None:
            return None
        token = secrets.token_urlsafe(32)
        token_hash = hashlib.sha256(token.encode("ascii")).hexdigest()
        now = int(time.time())
        expires_at = now + self.token_ttl_seconds
        with self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            connection.execute(
                "DELETE FROM compat_stream_tickets WHERE expires_at<=? OR token_hash IN "
                "(SELECT token_hash FROM compat_tokens WHERE expires_at<=? OR revoked_at IS NOT NULL)",
                (now, now),
            )
            connection.execute(
                "DELETE FROM compat_tokens WHERE expires_at<=? OR revoked_at IS NOT NULL",
                (now,),
            )
            active_count = connection.execute(
                "SELECT COUNT(*) FROM compat_tokens WHERE user_id=? AND expires_at>? "
                "AND revoked_at IS NULL",
                (user.id, now),
            ).fetchone()[0]
            if active_count >= self.MAX_ACTIVE_TOKENS_PER_USER:
                raise CompatibilityTokenLimitError("Viewer compatibility token limit reached")
            connection.execute(
                "INSERT INTO compat_tokens(token_hash,user_id,expires_at) VALUES(?,?,?)",
                (token_hash, user.id, expires_at),
            )
        return token, user

    def authorize(self, token: str) -> Any | None:
        if not token or len(token) > 256:
            return None
        token_hash = hashlib.sha256(token.encode("utf-8")).hexdigest()
        with self._connect() as connection:
            row = connection.execute(
                "SELECT user_id FROM compat_tokens WHERE token_hash=? AND expires_at>? "
                "AND revoked_at IS NULL",
                (token_hash, int(time.time())),
            ).fetchone()
        if row is None:
            return None
        return self.user_manager.get_user(str(row["user_id"]))

    def revoke(self, token: str) -> bool:
        if not token or len(token) > 256:
            return False
        token_hash = hashlib.sha256(token.encode("utf-8")).hexdigest()
        now = int(time.time())
        with self._connect() as connection:
            cursor = connection.execute(
                "UPDATE compat_tokens SET revoked_at=? WHERE token_hash=? AND revoked_at IS NULL",
                (now, token_hash),
            )
            connection.execute(
                "DELETE FROM compat_stream_tickets WHERE token_hash=?", (token_hash,),
            )
            if cursor.rowcount:
                connection.execute(
                    "UPDATE compat_sessions SET state='stopped',stopped_at=?,updated_at=? "
                    "WHERE token_hash=? AND state!='stopped'",
                    (now, now, token_hash),
                )
        return cursor.rowcount == 1

    def view_id(self, user_id: str, principal_scope: str, media_type: str) -> str:
        identity = f"ozma-media-view:{user_id}:{principal_scope}:{media_type}"
        return str(uuid.uuid5(uuid.NAMESPACE_URL, identity))

    def compat_item_id(
        self, user_id: str, principal_scope: str, provider: str, provider_item_id: str,
    ) -> str:
        if not all(isinstance(value, str) and value.strip() for value in (
            user_id, principal_scope, provider, provider_item_id,
        )):
            raise ValueError("Compatibility item identity is invalid.")
        stable_id = str(uuid.uuid5(
            uuid.NAMESPACE_URL,
            f"ozma-media-item:{user_id}:{principal_scope}:{provider}:{provider_item_id}",
        ))
        with self._connect() as connection:
            connection.execute(
                "INSERT OR IGNORE INTO compat_item_ids(compat_id,user_id,principal_scope,provider,provider_item_id) "
                "VALUES(?,?,?,?,?)",
                (stable_id, user_id, principal_scope, provider, provider_item_id),
            )
            row = connection.execute(
                "SELECT provider,provider_item_id FROM compat_item_ids "
                "WHERE compat_id=? AND user_id=? AND principal_scope=?",
                (stable_id, user_id, principal_scope),
            ).fetchone()
        if row is None or row[0] != provider or row[1] != provider_item_id:
            raise RuntimeError("Compatibility item identity collided with another catalog item.")
        return stable_id

    def resolve_compat_item_id(
        self, user_id: str, principal_scope: str, compat_id: str,
    ) -> tuple[str, str] | None:
        with self._connect() as connection:
            row = connection.execute(
                "SELECT provider,provider_item_id FROM compat_item_ids "
                "WHERE compat_id=? AND user_id=? AND principal_scope=?",
                (compat_id, user_id, principal_scope),
            ).fetchone()
        return (str(row[0]), str(row[1])) if row else None

    def issue_stream_ticket(
        self, token: str, user_id: str, item_id: str, offer_id: str, grant_id: str,
        *, ttl_seconds: int = 300,
    ) -> str:
        if (
            isinstance(ttl_seconds, bool) or not isinstance(ttl_seconds, int)
            or not 60 <= ttl_seconds <= 4 * 60 * 60
        ):
            raise ValueError("Compatibility stream ticket lifetime is outside its bound.")
        if not all(isinstance(value, str) and value.strip() for value in (
            token, user_id, item_id, offer_id, grant_id,
        )):
            raise ValueError("Compatibility stream ticket identity is invalid.")
        token_hash = hashlib.sha256(token.encode("utf-8")).hexdigest()
        authorized_user = self.authorize(token)
        if authorized_user is None or authorized_user.id != user_id:
            raise ValueError("Compatibility stream ticket requires the matching active user token.")
        ticket = secrets.token_urlsafe(32)
        ticket_hash = hashlib.sha256(ticket.encode("ascii")).hexdigest()
        now = int(time.time())
        with self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            connection.execute(
                "DELETE FROM compat_stream_tickets WHERE expires_at<=? OR revoked_at IS NOT NULL",
                (now,),
            )
            active_count = connection.execute(
                "SELECT COUNT(*) FROM compat_stream_tickets WHERE user_id=? AND expires_at>? "
                "AND revoked_at IS NULL",
                (user_id, now),
            ).fetchone()[0]
            total_count = connection.execute(
                "SELECT COUNT(*) FROM compat_stream_tickets WHERE expires_at>? AND revoked_at IS NULL",
                (now,),
            ).fetchone()[0]
            if (
                active_count >= self.MAX_ACTIVE_STREAM_TICKETS_PER_USER
                or total_count >= self.MAX_ACTIVE_STREAM_TICKETS_TOTAL
            ):
                raise PlaybackTicketLimitError("Viewer stream ticket limit reached")
            connection.execute(
                "INSERT INTO compat_stream_tickets(ticket_hash,token_hash,user_id,item_id,offer_id,grant_id,expires_at) "
                "VALUES(?,?,?,?,?,?,?)",
                (ticket_hash, token_hash, user_id, item_id, offer_id, grant_id, now + ttl_seconds),
            )
        return ticket

    def revoke_stream_ticket(self, ticket: str) -> bool:
        """Revoke one issued ticket without affecting its MediaBrowser login."""
        if not isinstance(ticket, str) or not ticket or len(ticket) > 256:
            return False
        ticket_hash = hashlib.sha256(ticket.encode("utf-8")).hexdigest()
        with self._connect() as connection:
            cursor = connection.execute(
                "UPDATE compat_stream_tickets SET revoked_at=? "
                "WHERE ticket_hash=? AND revoked_at IS NULL",
                (int(time.time()), ticket_hash),
            )
        return cursor.rowcount == 1

    def bind_hls_session(self, play_session_id: str, hls_session_id: str) -> None:
        if not play_session_id or not re.fullmatch(r"[0-9a-f]{32}", hls_session_id):
            raise ValueError("Compatibility HLS session identity is invalid.")
        with self._connect() as connection:
            connection.execute(
                "INSERT INTO compat_session_hls(play_session_id,hls_session_id) VALUES(?,?)",
                (play_session_id, hls_session_id),
            )

    def hls_session_for_playback(self, play_session_id: str) -> str | None:
        with self._connect() as connection:
            row = connection.execute(
                "SELECT hls_session_id FROM compat_session_hls WHERE play_session_id=?",
                (play_session_id,),
            ).fetchone()
        return str(row[0]) if row else None

    def clear_hls_session(self, play_session_id: str) -> str | None:
        with self._connect() as connection:
            row = connection.execute(
                "SELECT hls_session_id FROM compat_session_hls WHERE play_session_id=?",
                (play_session_id,),
            ).fetchone()
            connection.execute(
                "DELETE FROM compat_session_hls WHERE play_session_id=?", (play_session_id,),
            )
        return str(row[0]) if row else None

    def playback_session_is_active_for_ticket(
        self, play_session_id: str, item_id: str, ticket: dict[str, str],
    ) -> bool:
        required = ("token_hash", "user_id", "offer_id", "grant_id")
        if not play_session_id or not item_id or any(not ticket.get(key) for key in required):
            return False
        with self._connect() as connection:
            row = connection.execute(
                "SELECT 1 FROM compat_sessions WHERE session_id=? AND token_hash=? AND user_id=? "
                "AND item_id=? AND offer_id=? AND grant_id=? AND state!='stopped'",
                (play_session_id, ticket["token_hash"], ticket["user_id"], item_id,
                 ticket["offer_id"], ticket["grant_id"]),
            ).fetchone()
        return row is not None and self.stream_ticket_is_active(ticket, item_id)

    def authorize_stream_ticket(self, ticket: str, item_id: str) -> dict[str, str] | None:
        if not ticket or len(ticket) > 256 or not item_id:
            return None
        ticket_hash = hashlib.sha256(ticket.encode("utf-8")).hexdigest()
        with self._connect() as connection:
            row = connection.execute(
                "SELECT t.token_hash,t.user_id,t.offer_id,t.grant_id FROM compat_stream_tickets t "
                "JOIN compat_tokens a ON a.token_hash=t.token_hash "
                "WHERE t.ticket_hash=? AND t.item_id=? AND t.expires_at>? AND t.revoked_at IS NULL "
                "AND a.expires_at>? AND a.revoked_at IS NULL",
                (ticket_hash, item_id, int(time.time()), int(time.time())),
            ).fetchone()
        if row is None or self.user_manager.get_user(str(row[1])) is None:
            return None
        return {
            "token_hash": str(row[0]), "user_id": str(row[1]),
            "offer_id": str(row[2]), "grant_id": str(row[3]),
            "ticket_hash": ticket_hash,
        }

    def stream_ticket_is_active(self, ticket: dict[str, str], item_id: str) -> bool:
        """Revalidate a stream ticket and its login token during byte delivery."""
        required = ("ticket_hash", "token_hash", "user_id", "offer_id", "grant_id")
        if not item_id or any(not ticket.get(key) for key in required):
            return False
        now = int(time.time())
        with self._connect() as connection:
            row = connection.execute(
                "SELECT 1 FROM compat_stream_tickets t JOIN compat_tokens a "
                "ON a.token_hash=t.token_hash WHERE t.ticket_hash=? AND t.token_hash=? "
                "AND t.user_id=? AND t.item_id=? AND t.offer_id=? AND t.grant_id=? "
                "AND t.expires_at>? AND t.revoked_at IS NULL "
                "AND a.expires_at>? AND a.revoked_at IS NULL",
                (
                    ticket["ticket_hash"], ticket["token_hash"], ticket["user_id"],
                    item_id, ticket["offer_id"], ticket["grant_id"], now, now,
                ),
            ).fetchone()
        return row is not None and self.user_manager.get_user(ticket["user_id"]) is not None

    def create_playback_session(
        self, token: str, user_id: str, item_id: str, offer_id: str, grant_id: str,
        *, device_id: str = "", device_name: str = "", duration_ticks: int | None = None,
    ) -> str:
        user = self.authorize(token)
        if user is None or user.id != user_id:
            raise ValueError("Playback session requires the matching active user token.")
        if duration_ticks is not None and not 0 <= duration_ticks <= 10**14:
            raise ValueError("Playback duration is outside its supported bound.")
        session_id = str(uuid.uuid4())
        now = int(time.time())
        token_hash = hashlib.sha256(token.encode("utf-8")).hexdigest()
        with self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            connection.execute(
                "UPDATE compat_sessions SET state='stopped',stopped_at=?,updated_at=? "
                "WHERE user_id=? AND state!='stopped' AND updated_at<?",
                (now, now, user_id, now - self.SESSION_IDLE_TTL_SECONDS),
            )
            connection.execute(
                "DELETE FROM compat_sessions WHERE user_id=? AND state='stopped' AND stopped_at<?",
                (user_id, now - self.STOPPED_SESSION_RETENTION_SECONDS),
            )
            active_count = connection.execute(
                "SELECT COUNT(*) FROM compat_sessions WHERE user_id=? AND state!='stopped'",
                (user_id,),
            ).fetchone()[0]
            if active_count >= self.MAX_ACTIVE_SESSIONS_PER_USER:
                raise PlaybackSessionLimitError("Viewer playback session limit reached")
            connection.execute(
                "INSERT INTO compat_sessions(session_id,token_hash,user_id,item_id,offer_id,grant_id,"
                "device_id,device_name,started_at,updated_at,duration_ticks,state) "
                "VALUES(?,?,?,?,?,?,?,?,?,?,?,'created')",
                (session_id, token_hash, user_id, item_id, offer_id, grant_id,
                 device_id[:128], device_name[:128], now, now, duration_ticks),
            )
        return session_id

    def playback_session(self, session_id: str, user_id: str, token: str) -> dict[str, Any] | None:
        if not session_id or not user_id or not token:
            return None
        token_hash = hashlib.sha256(token.encode("utf-8")).hexdigest()
        with self._connect() as connection:
            row = connection.execute(
                "SELECT session_id,token_hash,user_id,item_id,offer_id,grant_id,device_id,device_name,"
                "started_at,updated_at,position_ticks,duration_ticks,is_paused,state,stopped_at "
                "FROM compat_sessions WHERE session_id=? AND user_id=? AND token_hash=?",
                (session_id, user_id, token_hash),
            ).fetchone()
        if row is None:
            return None
        names = (
            "session_id", "token_hash", "user_id", "item_id", "offer_id", "grant_id",
            "device_id", "device_name", "started_at", "updated_at", "position_ticks",
            "duration_ticks", "is_paused", "state", "stopped_at",
        )
        session = dict(zip(names, row))
        if session["state"] != "stopped" and int(session["updated_at"]) < int(time.time()) - self.SESSION_IDLE_TTL_SECONDS:
            self.stop_playback_session(session_id, user_id, token)
            return None
        return session

    def update_playback_session(
        self, session_id: str, user_id: str, token: str, *, position_ticks: int | None,
        is_paused: bool | None, start: bool = False,
    ) -> bool:
        if position_ticks is not None and (
            isinstance(position_ticks, bool) or not 0 <= position_ticks <= 10**14
        ):
            raise ValueError("Playback position is outside its supported bound.")
        session = self.playback_session(session_id, user_id, token)
        if session is None or session["state"] == "stopped":
            return False
        if position_ticks is None:
            position_ticks = int(session["position_ticks"])
        if session["duration_ticks"] is not None:
            position_ticks = min(position_ticks, int(session["duration_ticks"]))
        paused = bool(session["is_paused"]) if is_paused is None else is_paused
        state = "playing" if start or session["state"] == "playing" else "created"
        token_hash = hashlib.sha256(token.encode("utf-8")).hexdigest()
        with self._connect() as connection:
            cursor = connection.execute(
                "UPDATE compat_sessions SET position_ticks=?,is_paused=?,state=?,updated_at=? "
                "WHERE session_id=? AND token_hash=? AND user_id=? AND state!='stopped'",
                (position_ticks, int(paused), state, int(time.time()), session_id, token_hash, user_id),
            )
        return cursor.rowcount == 1

    def stop_playback_session(self, session_id: str, user_id: str, token: str) -> bool:
        token_hash = hashlib.sha256(token.encode("utf-8")).hexdigest()
        now = int(time.time())
        with self._connect() as connection:
            cursor = connection.execute(
                "UPDATE compat_sessions SET state='stopped',stopped_at=?,updated_at=? "
                "WHERE session_id=? AND token_hash=? AND user_id=? AND state!='stopped'",
                (now, now, session_id, token_hash, user_id),
            )
        return cursor.rowcount == 1

    def active_playback_sessions(self, user_id: str, token: str) -> list[dict[str, Any]]:
        token_hash = hashlib.sha256(token.encode("utf-8")).hexdigest()
        now = int(time.time())
        with self._connect() as connection:
            connection.execute(
                "UPDATE compat_sessions SET state='stopped',stopped_at=?,updated_at=? "
                "WHERE user_id=? AND state!='stopped' AND updated_at<?",
                (now, now, user_id, now - self.SESSION_IDLE_TTL_SECONDS),
            )
            connection.execute(
                "DELETE FROM compat_sessions WHERE user_id=? AND state='stopped' AND stopped_at<?",
                (user_id, now - self.STOPPED_SESSION_RETENTION_SECONDS),
            )
            rows = connection.execute(
                "SELECT session_id,token_hash,user_id,item_id,offer_id,grant_id,device_id,device_name,"
                "started_at,updated_at,position_ticks,duration_ticks,is_paused,state,stopped_at "
                "FROM compat_sessions WHERE user_id=? AND token_hash=? AND state='playing' "
                "ORDER BY started_at DESC LIMIT 32",
                (user_id, token_hash),
            ).fetchall()
        names = (
            "session_id", "token_hash", "user_id", "item_id", "offer_id", "grant_id",
            "device_id", "device_name", "started_at", "updated_at", "position_ticks",
            "duration_ticks", "is_paused", "state", "stopped_at",
        )
        return [dict(zip(names, row)) for row in rows]

    @staticmethod
    def token_from_request(request: Request) -> str:
        token = request.headers.get("x-emby-token", "").strip()
        if token:
            return token
        authorization = request.headers.get("authorization", "")
        if authorization.lower().startswith("mediabrowser "):
            match = re.search(r'(?:^|,)\s*Token="([^"\\]*)"', authorization[13:], re.I)
            return match.group(1) if match else ""
        return ""

    @staticmethod
    def canonical_path(path: str) -> str:
        return (path[5:] if path.casefold().startswith("/emby/") else path).casefold()

    @classmethod
    def is_public_path(cls, path: str) -> bool:
        return cls.canonical_path(path) in {
            "/system/info/public", "/users/authenticatebyname",
            "/users/public", "/quickconnect/enabled", "/branding/configuration",
        }

    @classmethod
    def is_protected_path(cls, path: str) -> bool:
        canonical = cls.canonical_path(path)
        return canonical in {
            "/users/me", "/sessions", "/sessions/logout", "/sessions/playing",
            "/sessions/playing/progress", "/sessions/playing/stopped",
            "/sessions/capabilities/full", "/displaypreferences/usersettings",
            "/system/endpoint", "/system/info", "/playback/bitratetest",
            "/userviews", "/syncplay/list", "/useritems/resume", "/shows/nextup",
            "/items/latest", "/items/filters", "/items/filters2", "/studios", "/items",
        } or bool(
            re.fullmatch(
                r"/users/[0-9a-f-]{36}(?:/(?:views|items(?:/[0-9a-f-]{36}(?:/userdata)?)?))?",
                canonical,
            )
            or re.fullmatch(r"/items/[0-9a-f-]{36}(?:/playbackinfo)?", canonical)
            or re.fullmatch(r"/useritems/[0-9a-f-]{36}/userdata", canonical)
            or re.fullmatch(r"/users/[0-9a-f-]{36}/items/[0-9a-f-]{36}/intros", canonical)
            or re.fullmatch(
                r"/items/[0-9a-f-]{36}/(?:ancestors|thememedia|similar|collections)", canonical,
            )
            or re.fullmatch(
                r"/items/[0-9a-f-]{36}/images/(?:primary|thumb|logo|art|banner|disc|box|backdrop)(?:/[0-3])?",
                canonical,
            )
            or re.fullmatch(r"/videos/[0-9a-f-]{36}/stream", canonical)
            or re.fullmatch(
                r"/videos/[0-9a-f-]{36}/hls/[0-9a-f-]{36}/[0-9a-f]{32}/"
                r"(?:master\.m3u8|[0-9]{2,4}p/(?:index\.m3u8|segment_[0-9]{5}\.ts))",
                canonical,
            )
        )

    @staticmethod
    def user_document(user: Any, server_id: str) -> dict[str, Any]:
        administrator = user.role == "owner"
        return {
            "Name": user.display_name or user.username,
            "ServerId": server_id,
            "Id": user.id,
            "HasPassword": bool(user.password_hash),
            "HasConfiguredPassword": bool(user.password_hash),
            "HasConfiguredEasyPassword": False,
            "Policy": {
                "IsAdministrator": administrator,
                "IsHidden": False,
                "IsDisabled": False,
            "EnableMediaPlayback": True,
                "EnableRemoteAccess": True,
            "EnableRemoteControlOfOtherUsers": False,
            "EnableSharedDeviceControl": False,
            "EnablePlaybackRemuxing": True,
            "ForceRemoteSourceTranscoding": False,
            "EnableContentDeletion": False,
            "EnableContentDownloading": True,
            "EnableSyncTranscoding": True,
            "EnableAudioPlaybackTranscoding": True,
            "EnableVideoPlaybackTranscoding": True,
            "EnableMediaConversion": True,
            "EnableLiveTvAccess": False,
            "EnableLiveTvManagement": False,
            "EnablePublicSharing": False,
            "EnableAllDevices": True,
            "EnabledDevices": [],
            "EnableAllFolders": True,
            "EnabledFolders": [],
            },
            # Jellyfin Web reads these preferences before requesting
            # PlaybackInfo. This compatibility surface is read-only.
            "Configuration": {
                "RememberAudioSelections": False,
                "RememberSubtitleSelections": False,
            },
        }


def build_router(runtime: JellyfinCompatibilityRuntime) -> APIRouter:
    router = APIRouter()

    media_type_names = {"movie": "Movie", "series": "Series", "episode": "Episode"}
    jellyfin_types = {value.casefold(): key for key, value in media_type_names.items()}

    def direct_profile_matches(device_profile: dict[str, Any], presentation: Any, path: Path) -> bool:
        profiles = device_profile.get("DirectPlayProfiles")
        codec_profiles = device_profile.get("CodecProfiles", [])
        if (
            not isinstance(profiles, list) or not profiles or len(profiles) > 64
            or not isinstance(codec_profiles, list) or len(codec_profiles) > 128
        ):
            return False
        extension = path.suffix.lower().lstrip(".")
        if not extension or presentation.video is None:
            return False
        video_codec = presentation.video.codec.casefold()
        video_codec_aliases = {video_codec}
        if video_codec == "h265":
            video_codec_aliases.add("hevc")
        elif video_codec == "hevc":
            video_codec_aliases.add("h265")
        elif video_codec == "h264":
            video_codec_aliases.add("avc")
        elif video_codec == "avc":
            video_codec_aliases.add("h264")
        audio_codecs = {track.codec.casefold() for track in presentation.audio_tracks}
        subtitle_codecs = {
            (track.codec or "").casefold() for track in presentation.subtitle_tracks
        }

        video = presentation.video
        range_type = None
        if video.hdr_format:
            range_type = {
                "dolby_vision": "DOVI",
                "hdr10": "HDR10",
                "hdr10_plus": "HDR10Plus",
                "hlg": "HLG",
            }.get(video.hdr_format.casefold())
        elif video.hdr is False:
            range_type = "SDR"
        facts: dict[str, int | str | None] = {
            "VideoRangeType": range_type,
            "VideoBitDepth": video.bit_depth,
            "Width": video.width or None,
            "Height": video.height or None,
        }
        for codec_profile in codec_profiles:
            if not isinstance(codec_profile, dict):
                return False
            profile_type = codec_profile.get("Type")
            if not isinstance(profile_type, str) or profile_type.casefold() != "video":
                return False
            profile_codec = codec_profile.get("Codec")
            if profile_codec:
                if not isinstance(profile_codec, str):
                    return False
                codecs = {part.strip().casefold() for part in profile_codec.split(",")}
                if not (codecs & video_codec_aliases):
                    continue
            conditions = codec_profile.get("Conditions", [])
            if not isinstance(conditions, list) or len(conditions) > 32:
                return False
            for condition in conditions:
                if not isinstance(condition, dict):
                    return False
                prop = condition.get("Property")
                operator = condition.get("Condition")
                expected = condition.get("Value")
                if (
                    not isinstance(prop, str) or prop not in facts
                    or not isinstance(operator, str) or not isinstance(expected, str)
                ):
                    return False
                actual = facts[prop]
                if actual is None:
                    return False
                if operator == "Equals":
                    matches = str(actual).casefold() == expected.casefold()
                elif operator == "NotEquals":
                    matches = str(actual).casefold() != expected.casefold()
                elif operator in {"LessThanEqual", "GreaterThanEqual"}:
                    try:
                        actual_number, expected_number = float(actual), float(expected)
                    except (TypeError, ValueError):
                        return False
                    matches = (
                        actual_number <= expected_number
                        if operator == "LessThanEqual"
                        else actual_number >= expected_number
                    )
                else:
                    return False
                if not matches:
                    return False
        for profile in profiles:
            if not isinstance(profile, dict) or str(profile.get("Type", "")).casefold() != "video":
                continue
            containers = {
                value.strip().casefold()
                for value in str(profile.get("Container", "")).split(",") if value.strip()
            }
            supported_video = {
                value.strip().casefold()
                for value in str(profile.get("VideoCodec", "")).split(",") if value.strip()
            }
            audio_value = str(profile.get("AudioCodec", ""))
            supported_audio = {
                value.strip().casefold() for value in audio_value.split(",") if value.strip()
            }
            supported_subtitles = {
                value.strip().casefold()
                for value in str(profile.get("SubtitleCodec", "")).split(",") if value.strip()
            }
            if (
                (not containers or extension in containers)
                and (not supported_video or bool(supported_video & video_codec_aliases))
                and (not supported_audio or audio_codecs.issubset(supported_audio))
                and (not supported_subtitles or subtitle_codecs.issubset(supported_subtitles))
            ):
                return True
        return False

    async def playback_source(
        request: Request, user_id: str, item_id: str, *,
        expected_offer_id: str | None = None, expected_grant_id: str | None = None,
    ):
        index, principal_scope = scoped_catalog(request, user_id)
        identity = runtime.resolve_compat_item_id(user_id, principal_scope, item_id)
        if identity is None:
            raise HTTPException(404, "Item not found")
        provider, provider_item_id = identity
        item = index.get_catalog_item(principal_scope, provider, provider_item_id)
        if item is None:
            raise HTTPException(404, "Item not found")
        media_identity = item.get("media_identity")
        if not isinstance(media_identity, dict) or not media_identity.get("work_id"):
            raise HTTPException(404, "Item has no verified playback identity")
        catalog_runtime = getattr(request.app.state, "media_catalog_runtime", None)
        if catalog_runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        _index, adapter, _scope, _principal_user_id = catalog_runtime
        if __package__:
            from .media_index import CatalogError
        else:
            from media_index import CatalogError
        try:
            if expected_offer_id is not None:
                authorized = index.authorize_delivery_offer(principal_scope, expected_offer_id)
                if authorized is None or authorized[1].grant_id != expected_grant_id:
                    raise HTTPException(403, "Playback offer grant is no longer active")
                offer, grant = authorized
            else:
                candidates = index.list_delivery_offers_for_work(
                    principal_scope, media_identity["work_id"], limit=1000,
                )
                candidates = sorted(
                    (candidate for candidate in candidates if (
                        candidate.provider == provider
                        and candidate.provider_item_id == provider_item_id
                        and candidate.edition_id == media_identity.get("edition_id")
                        and candidate.readiness.value == "ready"
                    )),
                    key=lambda candidate: (
                        candidate.width * candidate.height, candidate.width,
                        candidate.height, candidate.offer_id,
                    ), reverse=True,
                )
                authorized = None
                for candidate in candidates:
                    authorized = index.authorize_delivery_offer(principal_scope, candidate.offer_id)
                    if authorized is not None:
                        break
                if authorized is None:
                    raise HTTPException(404, "No ready direct-play offer is available")
                offer, grant = authorized
        except HTTPException:
            raise
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Playback offer authorization is unavailable") from exc
        if offer.provider != provider or offer.provider_item_id != provider_item_id:
            raise HTTPException(403, "Playback offer does not match the requested catalog item")
        if __package__:
            from .media_delivery import configured_source_roots, open_verified_media_file
        else:
            from media_delivery import configured_source_roots, open_verified_media_file
        evidence = offer.verified_readiness_evidence
        assert evidence is not None
        try:
            roots = configured_source_roots()
            if not roots:
                raise ValueError("Media source roots are not configured.")
            if offer.provider == "ozma-local":
                if __package__:
                    from .media_library import resolve_registered_local_path
                else:
                    from media_library import resolve_registered_local_path
                media_path = resolve_registered_local_path(
                    index, principal_scope, offer.provider_item_id, roots,
                )
            else:
                media_path = index.resolve_migration_adoption_path(
                    principal_scope, offer.provider, offer.provider_item_id,
                    allowed_roots=roots,
                )
                if media_path is None:
                    if adapter is None:
                        raise ValueError("The configured provider cannot resolve local media paths.")
                    media_path = await adapter.resolve_local_item_path(
                        item_id=offer.provider_item_id, allowed_roots=roots,
                    )
            if media_path is None:
                raise ValueError("Registered media path could not be resolved.")
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(404, "Verified media source is unavailable") from exc
        try:
            fd, size, digest, descriptor_identity = await asyncio.to_thread(
                open_verified_media_file, media_path,
                expected_sha256=evidence.content_sha256 or "",
                expected_path_sha256=evidence.destination_path_sha256 or "",
            )
        except (OSError, ValueError, RuntimeError) as exc:
            raise HTTPException(404, "Verified media source is unavailable") from exc
        return index, principal_scope, adapter, item, offer, grant, media_path, fd, size, digest, descriptor_identity

    def scoped_catalog(request: Request, user_id: str):
        context = getattr(request.state, "auth", None)
        if context is None or context.user_id != user_id:
            raise HTTPException(404, "User not found")
        catalog = getattr(request.app.state, "media_catalog_runtime", None)
        if catalog is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = catalog
        if principal_user_id != user_id:
            raise HTTPException(403, "Media catalog is not bound to this user")
        return index, principal_scope

    def item_document(
        user_id: str, principal_scope: str, index: Any, item: dict[str, Any],
    ) -> dict[str, Any]:
        provider, provider_item_id = item.get("provider"), item.get("provider_item_id")
        media_type = item.get("media_type")
        jellyfin_type = media_type_names.get(media_type)
        if not all(isinstance(value, str) and value for value in (
            provider, provider_item_id, jellyfin_type,
        )):
            raise HTTPException(502, "Catalog item identity is invalid")
        metadata = item.get("metadata")
        if not isinstance(metadata, dict):
            metadata = {}
        identity = item.get("media_identity")
        work_id = identity.get("work_id") if isinstance(identity, dict) else None
        edition_id = identity.get("edition_id") if isinstance(identity, dict) else None
        media_source_count = 0
        if isinstance(work_id, str) and work_id:
            try:
                for candidate in index.list_delivery_offers_for_work(
                    principal_scope, work_id, limit=100,
                ):
                    if (
                        candidate.edition_id != edition_id
                        or candidate.provider != provider
                        or candidate.provider_item_id != provider_item_id
                    ):
                        continue
                    authorized = index.authorize_delivery_offer(
                        principal_scope, candidate.offer_id,
                    )
                    if authorized is not None:
                        media_source_count = 1
                        break
            except (OSError, sqlite3.Error, ValueError, RuntimeError):
                media_source_count = 0
        safe_fields = (
            "Overview", "Genres", "Tags", "Studios", "People", "OriginalTitle",
            "SortName", "OfficialRating", "CommunityRating", "PremiereDate",
            "RunTimeTicks", "IndexNumber", "ParentIndexNumber", "SeriesName",
            "SeasonName", "ProviderIds",
        )
        document = {
            "Id": runtime.compat_item_id(user_id, principal_scope, provider, provider_item_id),
            "Name": item.get("title") or metadata.get("Name") or "",
            "Type": jellyfin_type,
            "MediaType": "Video",
            "IsFolder": False,
            "CanPlay": media_source_count > 0,
            "MediaSourceCount": media_source_count,
            "ServerId": runtime.server_id,
            "ProviderIds": item.get("provider_ids") or {},
            "UserData": {},
        }
        year = item.get("release_year")
        if isinstance(year, int) and not isinstance(year, bool):
            document["ProductionYear"] = year
        for key in safe_fields:
            if key in metadata and key not in {"ProviderIds", "Path", "MediaSources", "ExternalUrls"}:
                document[key] = metadata[key]
        image_tags = {}
        if provider == "jellyfin":
            for image_type in ("Primary", "Backdrop"):
                artwork = index.get_migration_artwork(
                    principal_scope, "item", provider_item_id, image_type, 0,
                )
                if artwork is not None:
                    image_tags[image_type] = artwork["sha256"]
        if image_tags:
            document["ImageTags"] = image_tags
        document["UserData"] = provider_user_data(index, principal_scope, item)
        return document

    def provider_user_data(index: Any, principal_scope: str, item: dict[str, Any]) -> dict[str, Any]:
        """Project only the last fresh provider observation; compatibility is read-only."""
        if item.get("provider") != "jellyfin":
            return {}
        identity = item.get("media_identity")
        work_id = identity.get("work_id") if isinstance(identity, dict) else None
        provider_item_id = item.get("provider_item_id")
        if not isinstance(provider_item_id, str):
            return {}
        progress = None
        if work_id:
            try:
                progress = index.get_provider_playback_progress(
                    principal_scope, work_id, provider_item_id,
                )
            except (OSError, sqlite3.Error, ValueError):
                progress = None
        if progress is not None:
            projected = {
                "Played": bool(progress["watched"]),
                "PlaybackPositionTicks": int(progress["position_ms"] or 0) * 10_000,
            }
            if progress.get("duration_ms") is not None:
                projected["RunTimeTicks"] = int(progress["duration_ms"]) * 10_000
            metadata = item.get("metadata")
            source_user_data = metadata.get("UserData") if isinstance(metadata, dict) else None
            if isinstance(source_user_data, dict):
                for key in ("PlayCount", "LastPlayedDate", "IsFavorite", "PlayedPercentage"):
                    if key in source_user_data:
                        projected[key] = source_user_data[key]
            return projected
        metadata = item.get("metadata")
        user_data = metadata.get("UserData") if isinstance(metadata, dict) else None
        if not isinstance(user_data, dict):
            return {}
        return {
            key: user_data[key]
            for key in ("PlaybackPositionTicks", "Played", "PlayCount", "LastPlayedDate", "IsFavorite")
            if key in user_data
        }

    def view_document(
        user_id: str, principal_scope: str, media_type: str, index: Any,
    ) -> dict[str, Any]:
        is_movie = media_type == "movie"
        return {
            "Name": "Movies" if is_movie else ("Series" if media_type == "series" else "Episodes"),
            "Id": runtime.view_id(user_id, principal_scope, media_type),
            "ServerId": runtime.server_id,
            "Type": "CollectionFolder",
            "CollectionType": "movies" if is_movie else "tvshows",
            "IsFolder": True,
            "ChildCount": index.count_catalog_items(principal_scope, media_type=media_type),
        }

    def catalog_item_by_id(
        user_id: str, principal_scope: str, index: Any, compat_id: str,
    ) -> dict[str, Any] | None:
        identity = runtime.resolve_compat_item_id(user_id, principal_scope, compat_id)
        if identity is None:
            return None
        provider, provider_item_id = identity
        item = index.get_catalog_item(principal_scope, provider, provider_item_id)
        return item_document(user_id, principal_scope, index, item) if item is not None else None

    @router.get("/System/Info/Public")
    @router.get("/emby/System/Info/Public")
    async def public_server_info() -> dict[str, Any]:
        return {
            "LocalAddress": "",
            "ServerName": runtime.server_name,
            # Jellyfin Web rejects older versions before it attempts the
            # authentication flow. This is the advertised API baseline, not
            # an assertion that Ozma implements every Jellyfin 10.10.7 route.
            "Version": "10.10.7",
            "ProductName": "Ozma",
            "OperatingSystem": "Linux",
            "Id": runtime.server_id,
            "StartupWizardCompleted": True,
            "SupportsLibraryMonitor": False,
        }

    @router.get("/Users/Public")
    @router.get("/users/public")
    @router.get("/emby/Users/Public")
    async def public_users() -> list[dict[str, Any]]:
        # Do not expose account names on the unauthenticated compatibility API.
        # Clients can use their manual credential form instead.
        return []

    @router.get("/QuickConnect/Enabled")
    @router.get("/emby/QuickConnect/Enabled")
    async def quick_connect_enabled() -> dict[str, bool]:
        return {"Enabled": False}

    @router.get("/Branding/Configuration")
    @router.get("/emby/Branding/Configuration")
    async def branding_configuration() -> dict[str, Any]:
        return {"LoginDisclaimer": "", "CustomCss": "", "SplashscreenEnabled": False}

    @router.get("/System/Info")
    @router.get("/emby/System/Info")
    async def system_info(request: Request) -> dict[str, Any]:
        context = getattr(request.state, "auth", None)
        if context is None or not context.user_id:
            raise HTTPException(401, "Authentication required")
        return await public_server_info()

    @router.post("/Users/AuthenticateByName")
    @router.post("/Users/authenticatebyname")
    @router.post("/emby/Users/AuthenticateByName")
    @router.post("/emby/Users/authenticatebyname")
    async def authenticate_by_name(body: JellyfinLoginRequest, request: Request) -> dict[str, Any]:
        try:
            authenticated = runtime.authenticate(body.username, body.password)
        except CompatibilityTokenLimitError as exc:
            raise HTTPException(
                429, "Viewer compatibility token limit reached", headers={"Retry-After": "60"},
            ) from exc
        if authenticated is None:
            raise HTTPException(401, "Invalid username or password")
        token, user = authenticated
        device_id = request.headers.get("x-emby-device-id", "")[:128]
        device_name = request.headers.get("x-emby-device-name", "")[:128]
        client_name = request.headers.get("x-emby-client", "")[:128]
        user_document = runtime.user_document(user, runtime.server_id)
        return {
            "User": user_document,
            "SessionInfo": {
                "UserId": user.id,
                "UserName": user_document["Name"],
                "DeviceId": device_id,
                "DeviceName": device_name,
                "Client": client_name,
                "ServerId": runtime.server_id,
            },
            "AccessToken": token,
            "ServerId": runtime.server_id,
        }

    @router.get("/Users/Me")
    @router.get("/emby/Users/Me")
    async def current_user(request: Request) -> dict[str, Any]:
        context = getattr(request.state, "auth", None)
        user = runtime.user_manager.get_user(context.user_id) if context else None
        if user is None:
            raise HTTPException(401, "Authentication required")
        return runtime.user_document(user, runtime.server_id)

    @router.post("/Sessions/Capabilities/Full")
    @router.post("/emby/Sessions/Capabilities/Full")
    async def session_capabilities(request: Request) -> Response:
        context = getattr(request.state, "auth", None)
        if context is None or not context.user_id:
            raise HTTPException(401, "Authentication required")
        if len(await request.body()) > 64 * 1024:
            raise HTTPException(413, "Session capabilities exceed the supported size")
        return Response(status_code=204)

    @router.get("/DisplayPreferences/{preference_id}")
    @router.get("/emby/DisplayPreferences/{preference_id}")
    async def display_preferences(
        preference_id: str, request: Request,
    ) -> dict[str, Any]:
        context = getattr(request.state, "auth", None)
        user_id = request.query_params.get("userId", "")
        client = request.query_params.get("client", "")
        if context is None or not context.user_id or user_id != context.user_id:
            raise HTTPException(404, "User not found")
        if preference_id != "usersettings" or not client or len(client) > 64:
            raise HTTPException(404, "Display preferences are unavailable")
        return {
            "Id": preference_id,
            "SortBy": "SortName",
            "IndexBy": "SortName",
            "RememberIndexing": False,
            "PrimaryImageWidth": 250,
            "PrimaryImageHeight": 250,
            "CustomPrefs": {},
        }

    @router.get("/System/Endpoint")
    @router.get("/emby/System/Endpoint")
    async def system_endpoint(request: Request) -> dict[str, bool]:
        context = getattr(request.state, "auth", None)
        if context is None or not context.user_id:
            raise HTTPException(401, "Authentication required")
        return {"IsLocal": True, "IsInNetwork": True}

    @router.get("/Playback/BitrateTest")
    @router.get("/emby/Playback/BitrateTest")
    async def playback_bitrate_test(request: Request) -> Response:
        context = getattr(request.state, "auth", None)
        if context is None or not context.user_id:
            raise HTTPException(401, "Authentication required")
        try:
            size = int(request.query_params.get("Size", "500000"))
        except ValueError as exc:
            raise HTTPException(400, "Requested bitrate test size is invalid") from exc
        if not 1 <= size <= 5_000_000:
            raise HTTPException(400, "Requested bitrate test size is outside its bound")
        return Response(
            content=b"\0" * size, media_type="application/octet-stream",
            headers={"Cache-Control": "no-store"},
        )

    @router.get("/Users/{user_id}")
    @router.get("/emby/Users/{user_id}")
    async def get_user(user_id: str, request: Request) -> dict[str, Any]:
        context = getattr(request.state, "auth", None)
        if context is None or context.user_id != user_id:
            raise HTTPException(404, "User not found")
        user = runtime.user_manager.get_user(user_id)
        if user is None:
            raise HTTPException(404, "User not found")
        return runtime.user_document(user, runtime.server_id)

    @router.get("/Users/{user_id}/Views")
    @router.get("/emby/Users/{user_id}/Views")
    async def user_views(user_id: str, request: Request) -> dict[str, Any]:
        _index, principal_scope = scoped_catalog(request, user_id)
        return {
            "Items": [
                view_document(user_id, principal_scope, media_type, _index)
                for media_type in ("movie", "series")
            ],
            "TotalRecordCount": 2,
        }

    def query_value(request: Request, name: str, default: str = "") -> str:
        target = name.casefold()
        for key, value in request.query_params.multi_items():
            if key.casefold() == target:
                return value
        return default

    @router.get("/UserViews")
    @router.get("/emby/UserViews")
    async def all_user_views(request: Request) -> dict[str, Any]:
        context = getattr(request.state, "auth", None)
        user_id = request.query_params.get("userId", "")
        if context is None or user_id != context.user_id:
            raise HTTPException(404, "User not found")
        return await user_views(user_id, request)

    @router.get("/SyncPlay/List")
    @router.get("/emby/SyncPlay/List")
    async def syncplay_groups(request: Request) -> list[Any]:
        context = getattr(request.state, "auth", None)
        if context is None or not context.user_id:
            raise HTTPException(401, "Authentication required")
        return []

    @router.get("/Users/{user_id}/Items")
    @router.get("/emby/Users/{user_id}/Items")
    @router.get("/Items")
    @router.get("/emby/Items")
    async def user_items(request: Request, user_id: str | None = None) -> dict[str, Any]:
        context = getattr(request.state, "auth", None)
        effective_user_id = user_id or (context.user_id if context else "")
        index, principal_scope = scoped_catalog(request, effective_user_id)
        if __package__:
            from .media_index import CatalogSearchTooBroad, InvalidCatalogCursor, StaleCatalogCursor
        else:
            from media_index import CatalogSearchTooBroad, InvalidCatalogCursor, StaleCatalogCursor
        parent_id = query_value(request, "ParentId")
        requested_types = [value.strip() for value in query_value(request, "IncludeItemTypes").split(",") if value.strip()]
        allowed_types = {
            jellyfin_types[value.casefold()]
            for value in requested_types if value.casefold() in jellyfin_types
        }
        if requested_types and len(allowed_types) != len(requested_types):
            raise HTTPException(422, "IncludeItemTypes contains an unsupported media type")
        if not allowed_types:
            allowed_types = set(media_type_names)
        if parent_id:
            for media_type in media_type_names:
                if parent_id == runtime.view_id(effective_user_id, principal_scope, media_type):
                    allowed_types = {media_type}
                    break
            else:
                raise HTTPException(404, "Library view not found")
        try:
            start = int(query_value(request, "StartIndex", "0"))
            limit = int(query_value(request, "Limit", "100"))
        except ValueError as exc:
            raise HTTPException(422, "StartIndex and Limit must be integers") from exc
        if not 0 <= start <= 10_000 or not 1 <= limit <= 100:
            raise HTTPException(422, "Catalog page is outside its supported bounds")
        search_term = query_value(request, "SearchTerm").strip()
        if len(search_term) > 200:
            raise HTTPException(422, "SearchTerm is too long")

        media_types = tuple(sorted(allowed_types))
        try:
            total = sum(index.count_catalog_items(
                principal_scope, media_type=media_type, title_prefix=search_term or None,
            ) for media_type in media_types)
            page_rows: list[dict[str, Any]] = []
            next_cursor = None
            scanned = 0
            while len(page_rows) < start + limit and scanned <= 10_000:
                if search_term:
                    page = index.search_page(
                        principal_scope, search_term, limit=1000, mode="prefix", cursor=next_cursor,
                    )
                else:
                    page = index.browse_page(
                        principal_scope, limit=1000, cursor=next_cursor,
                    )
                matching = [row for row in page.items if row.get("media_type") in allowed_types]
                page_rows.extend(matching)
                scanned += len(page.items)
                if not page.next_cursor or not page.items:
                    break
                next_cursor = page.next_cursor
        except InvalidCatalogCursor as exc:
            raise HTTPException(400, "Catalog cursor is invalid") from exc
        except StaleCatalogCursor as exc:
            raise HTTPException(409, "Catalog changed while reading this page") from exc
        except CatalogSearchTooBroad as exc:
            raise HTTPException(422, "Catalog search exceeded its work budget") from exc
        selected = page_rows[start:start + limit]
        return {
            "Items": [item_document(effective_user_id, principal_scope, index, row) for row in selected],
            "TotalRecordCount": total,
            "StartIndex": start,
            "ServerId": runtime.server_id,
        }

    @router.get("/UserItems/Resume")
    @router.get("/emby/UserItems/Resume")
    async def resume_items(request: Request) -> list[dict[str, Any]]:
        context = getattr(request.state, "auth", None)
        user_id = request.query_params.get("userId", "")
        if context is None or user_id != context.user_id:
            raise HTTPException(404, "User not found")
        media_types = {value.casefold() for value in request.query_params.getlist("mediaTypes")}
        if media_types and not media_types.intersection({"video", "movie", "episode"}):
            return []
        try:
            limit = int(request.query_params.get("limit", "12"))
        except ValueError as exc:
            raise HTTPException(422, "Resume page size must be an integer") from exc
        if not 1 <= limit <= 100:
            raise HTTPException(422, "Resume page size is outside its supported bound")
        listing = await user_items(request, user_id)
        return [
            item for item in listing["Items"]
            if item.get("Type") in {"Movie", "Series", "Episode"}
            and isinstance(item.get("UserData"), dict)
            and int(item["UserData"].get("PlaybackPositionTicks", 0) or 0) > 0
            and not item["UserData"].get("Played", False)
        ][:limit]

    @router.get("/Shows/NextUp")
    @router.get("/emby/Shows/NextUp")
    async def next_up_items(request: Request) -> list[dict[str, Any]]:
        context = getattr(request.state, "auth", None)
        if context is None or request.query_params.get("userId") != context.user_id:
            raise HTTPException(404, "User not found")
        return []

    @router.get("/Items/Latest")
    @router.get("/emby/Items/Latest")
    async def latest_items(request: Request) -> list[dict[str, Any]]:
        context = getattr(request.state, "auth", None)
        user_id = request.query_params.get("userId", "")
        if context is None or user_id != context.user_id:
            raise HTTPException(404, "User not found")
        listing = await user_items(request, user_id)
        return listing["Items"]

    @router.get("/Items/Filters")
    @router.get("/emby/Items/Filters")
    @router.get("/Items/Filters2")
    @router.get("/emby/Items/Filters2")
    async def item_filters(request: Request) -> dict[str, Any]:
        context = getattr(request.state, "auth", None)
        user_id = query_value(request, "userId")
        if context is None or user_id != context.user_id:
            raise HTTPException(404, "User not found")
        index, principal_scope = scoped_catalog(request, user_id)
        parent_id = query_value(request, "ParentId")
        if parent_id and parent_id not in {
            runtime.view_id(user_id, principal_scope, media_type)
            for media_type in media_type_names
        }:
            raise HTTPException(404, "Library view not found")
        return {
            "Genres": [], "Studios": [], "Tags": [], "OfficialRatings": [],
            "Years": [], "PersonTypes": [], "Persons": [], "PersonIds": [],
        }

    @router.get("/Studios")
    @router.get("/emby/Studios")
    async def studios(request: Request) -> list[dict[str, Any]]:
        context = getattr(request.state, "auth", None)
        user_id = query_value(request, "userId")
        if context is None or user_id != context.user_id:
            raise HTTPException(404, "User not found")
        _index, principal_scope = scoped_catalog(request, user_id)
        parent_id = query_value(request, "ParentId")
        if parent_id and parent_id not in {
            runtime.view_id(user_id, principal_scope, media_type)
            for media_type in media_type_names
        }:
            raise HTTPException(404, "Library view not found")
        return []

    @router.get("/Users/{user_id}/Items/{item_id}")
    @router.get("/emby/Users/{user_id}/Items/{item_id}")
    @router.get("/Items/{item_id}")
    @router.get("/emby/Items/{item_id}")
    async def user_item(
        item_id: str, request: Request, user_id: str | None = None,
    ) -> dict[str, Any]:
        context = getattr(request.state, "auth", None)
        effective_user_id = user_id or (context.user_id if context else "")
        index, principal_scope = scoped_catalog(request, effective_user_id)
        requested_user = query_value(request, "UserId")
        if requested_user and requested_user != effective_user_id:
            raise HTTPException(404, "User not found")
        for media_type in media_type_names:
            if item_id == runtime.view_id(effective_user_id, principal_scope, media_type):
                return view_document(effective_user_id, principal_scope, media_type, index)
        item = catalog_item_by_id(effective_user_id, principal_scope, index, item_id)
        if item is None:
            raise HTTPException(404, "Item not found")
        return item

    @router.get("/Users/{user_id}/Items/{item_id}/Intros")
    @router.get("/emby/Users/{user_id}/Items/{item_id}/Intros")
    async def item_intros(user_id: str, item_id: str, request: Request) -> dict[str, list[Any]]:
        context = getattr(request.state, "auth", None)
        if context is None or context.user_id != user_id:
            raise HTTPException(404, "User not found")
        index, principal_scope = scoped_catalog(request, user_id)
        if catalog_item_by_id(user_id, principal_scope, index, item_id) is None:
            raise HTTPException(404, "Item not found")
        return {"Items": []}

    async def resolve_scoped_item(request: Request, item_id: str) -> tuple[str, str, Any, dict[str, Any]]:
        context = getattr(request.state, "auth", None)
        user_id = query_value(request, "UserId") or (context.user_id if context else "")
        if context is None or user_id != context.user_id:
            raise HTTPException(404, "User not found")
        index, principal_scope = scoped_catalog(request, user_id)
        item = catalog_item_by_id(user_id, principal_scope, index, item_id)
        if item is None:
            raise HTTPException(404, "Item not found")
        return user_id, principal_scope, index, item

    @router.get("/Items/{item_id}/Ancestors")
    @router.get("/emby/Items/{item_id}/Ancestors")
    async def item_ancestors(item_id: str, request: Request) -> list[dict[str, Any]]:
        user_id, principal_scope, index, item = await resolve_scoped_item(request, item_id)
        media_type = jellyfin_types.get(str(item.get("Type", "")).casefold())
        if media_type not in {"movie", "series"}:
            return []
        return [view_document(user_id, principal_scope, media_type, index)]

    @router.get("/Items/{item_id}/ThemeMedia")
    @router.get("/emby/Items/{item_id}/ThemeMedia")
    async def item_theme_media(item_id: str, request: Request) -> dict[str, Any]:
        await resolve_scoped_item(request, item_id)
        empty = {"Items": [], "TotalRecordCount": 0}
        return {"ThemeSongsResult": empty, "ThemeVideosResult": empty}

    @router.get("/Items/{item_id}/Similar")
    @router.get("/emby/Items/{item_id}/Similar")
    async def similar_items(item_id: str, request: Request) -> dict[str, Any]:
        await resolve_scoped_item(request, item_id)
        return {"Items": [], "TotalRecordCount": 0}

    @router.get("/Items/{item_id}/Collections")
    @router.get("/emby/Items/{item_id}/Collections")
    async def item_collections(item_id: str, request: Request) -> list[dict[str, Any]]:
        await resolve_scoped_item(request, item_id)
        return []

    @router.get("/UserItems/{item_id}/UserData")
    @router.get("/emby/UserItems/{item_id}/UserData")
    @router.get("/Users/{user_id}/Items/{item_id}/UserData")
    @router.get("/emby/Users/{user_id}/Items/{item_id}/UserData")
    async def item_user_data(
        item_id: str, request: Request, user_id: str | None = None,
    ) -> Response:
        context = getattr(request.state, "auth", None)
        effective_user_id = user_id or (context.user_id if context else "")
        index, principal_scope = scoped_catalog(request, effective_user_id)
        item = catalog_item_by_id(effective_user_id, principal_scope, index, item_id)
        if item is None:
            raise HTTPException(404, "Item not found")
        return Response(
            content=json.dumps(item["UserData"], separators=(",", ":")),
            media_type="application/json",
            headers={"X-Ozma-Progress-Mode": "provider-read-only", "Cache-Control": "private, no-store"},
        )

    @router.post("/Items/{item_id}/PlaybackInfo")
    @router.post("/emby/Items/{item_id}/PlaybackInfo")
    async def playback_info(
        item_id: str, request: Request, body: JellyfinPlaybackInfoRequest,
    ) -> dict[str, Any]:
        context = getattr(request.state, "auth", None)
        user_id = body.user_id or (context.user_id if context else "")
        if context is None or not user_id or user_id != context.user_id:
            raise HTTPException(404, "User not found")
        if body.media_source_id is not None and body.media_source_id != item_id:
            raise HTTPException(404, "Media source is unavailable")
        try:
            profile_bytes = json.dumps(body.device_profile, separators=(",", ":")).encode("utf-8")
        except (TypeError, ValueError) as exc:
            raise HTTPException(422, "DeviceProfile is invalid") from exc
        if len(profile_bytes) > 256 * 1024:
            raise HTTPException(413, "DeviceProfile exceeds its supported size")
        try:
            result = await playback_source(request, user_id, item_id)
        except HTTPException:
            raise
        index, principal_scope, _adapter, item, offer, grant, media_path, fd, _size, _digest, identity = result
        try:
            if __package__:
                from .media_delivery import media_descriptor_is_stable
                from .routing.probe import probe_local_file
            else:
                from media_delivery import media_descriptor_is_stable
                from routing.probe import probe_local_file
            presentation = await asyncio.to_thread(probe_local_file, media_path)
            if not media_descriptor_is_stable(fd, identity, path=media_path):
                raise ValueError("Media source changed during playback inspection")
        except Exception as exc:
            raise HTTPException(404, "Verified media format is unavailable") from exc
        finally:
            os.close(fd)
        direct_play = body.enable_direct_play and direct_profile_matches(
            body.device_profile, presentation, media_path,
        )
        hls_session = None
        if not direct_play:
            # This compatibility transcode profile is intentionally narrow:
            # clients must explicitly advertise HLS with H.264/AAC support.
            transcode_profiles = body.device_profile.get("TranscodingProfiles", [])
            hls_supported = body.enable_transcoding and isinstance(transcode_profiles, list) and any(
                isinstance(profile, dict)
                and str(profile.get("Type", "")).casefold() == "video"
                and "hls" in {part.strip().casefold() for part in str(profile.get("Protocol", "")).split(",")}
                and "h264" in {part.strip().casefold() for part in str(profile.get("VideoCodec", "")).split(",")}
                and "aac" in {part.strip().casefold() for part in str(profile.get("AudioCodec", "")).split(",")}
                for profile in transcode_profiles[:64]
            )
            if not hls_supported or presentation.video is None:
                return {
                    "MediaSources": [], "PlaySessionId": str(uuid.uuid4()),
                    "ErrorCode": "NoCompatibleStream",
                }
            try:
                if __package__:
                    from .media_hls import (
                        HlsPackagingError, configured_hls_root, configured_hls_video_encoder,
                        package_hls_vod, remove_hls_package,
                    )
                    from .media_index import CatalogError
                else:
                    from media_hls import (
                        HlsPackagingError, configured_hls_root, configured_hls_video_encoder,
                        package_hls_vod, remove_hls_package,
                    )
                    from media_index import CatalogError
                hls_root = configured_hls_root()
                encoder, gpu_index = configured_hls_video_encoder()
                if hls_root is None:
                    raise ValueError("HLS root is not configured")
                hls_session_id = uuid.uuid4().hex
                package_root = hls_root / hls_session_id
                expires_at = datetime.now(timezone.utc) + timedelta(hours=4)
                index.reserve_hls_session(
                    hls_session_id, principal_scope, offer.offer_id, grant.grant_id,
                    package_root, expires_at=expires_at,
                )
                try:
                    package = await asyncio.to_thread(
                        package_hls_vod, media_path,
                        expected_source_sha256=offer.verified_readiness_evidence.content_sha256,
                        source_revision=offer.source_revision, staging_root=hls_root,
                        package_id=hls_session_id, video_encoder=encoder, gpu_index=gpu_index,
                    )
                    hls_session = index.publish_hls_session(
                        hls_session_id, total_bytes=package.total_bytes,
                        audio_stream_index=package.audio_stream_index,
                        audio_language=package.audio_language,
                        subtitle_stream_index=package.subtitle_stream_index,
                        subtitle_language=package.subtitle_language,
                        subtitle_kind=package.subtitle_kind,
                    )
                except Exception:
                    stale = index.discard_hls_session(hls_session_id, principal_scope=principal_scope)
                    if stale is not None:
                        remove_hls_package(hls_root, stale)
                    raise
            except (CatalogError, OSError, ValueError, RuntimeError) as exc:
                if isinstance(exc, HlsPackagingError) and exc.code == "NVENC_UNAVAILABLE":
                    raise HTTPException(
                        503,
                        f"NVIDIA HLS encoding could not initialize on GPU {gpu_index}; "
                        "GPU memory or driver resources may be unavailable.",
                    ) from exc
                raise HTTPException(503, "HLS transcoding could not be prepared") from exc
        access_token = getattr(request.state, "jellyfin_compat_token", "")
        if not access_token:
            raise HTTPException(401, "A MediaBrowser session token is required")
        try:
            ticket = runtime.issue_stream_ticket(
                access_token, user_id, item_id, offer.offer_id, grant.grant_id,
                ttl_seconds=4 * 60 * 60 if hls_session is not None else 300,
            )
        except PlaybackTicketLimitError as exc:
            if hls_session is not None:
                stale = index.discard_hls_session(hls_session.session_id, principal_scope=principal_scope)
                if stale is not None:
                    if __package__:
                        from .media_hls import configured_hls_root, remove_hls_package
                    else:
                        from media_hls import configured_hls_root, remove_hls_package
                    root = configured_hls_root()
                    if root is not None:
                        remove_hls_package(root, stale)
            raise HTTPException(
                429, "Viewer stream ticket limit reached", headers={"Retry-After": "60"},
            ) from exc
        except (OSError, sqlite3.Error, ValueError) as exc:
            if hls_session is not None:
                stale = index.discard_hls_session(hls_session.session_id, principal_scope=principal_scope)
                if stale is not None:
                    if __package__:
                        from .media_hls import configured_hls_root, remove_hls_package
                    else:
                        from media_hls import configured_hls_root, remove_hls_package
                    root = configured_hls_root()
                    if root is not None:
                        remove_hls_package(root, stale)
            raise HTTPException(503, "Playback ticket could not be created") from exc
        duration_ticks = presentation.duration_ms * 10_000 if presentation.duration_ms is not None else None

        def rollback_unpublished_playback() -> None:
            try:
                runtime.revoke_stream_ticket(ticket)
            except (OSError, sqlite3.Error, ValueError):
                pass
            if hls_session is None:
                return
            try:
                stale = index.discard_hls_session(
                    hls_session.session_id, principal_scope=principal_scope,
                )
                if stale is not None:
                    if __package__:
                        from .media_hls import configured_hls_root, remove_hls_package
                    else:
                        from media_hls import configured_hls_root, remove_hls_package
                    root = configured_hls_root()
                    if root is not None:
                        remove_hls_package(root, stale)
            except (OSError, sqlite3.Error, ValueError, RuntimeError):
                pass

        try:
            play_session_id = runtime.create_playback_session(
                access_token, user_id, item_id, offer.offer_id, grant.grant_id,
                device_id=request.headers.get("x-emby-device-id", ""),
                device_name=request.headers.get("x-emby-device-name", ""),
                duration_ticks=duration_ticks,
            )
        except PlaybackSessionLimitError as exc:
            rollback_unpublished_playback()
            raise HTTPException(
                429, "Viewer playback session limit reached", headers={"Retry-After": "60"},
            ) from exc
        except (OSError, sqlite3.Error, ValueError) as exc:
            rollback_unpublished_playback()
            raise HTTPException(503, "Playback session could not be created") from exc
        if hls_session is not None:
            runtime.bind_hls_session(play_session_id, hls_session.session_id)
        encoded_id = quote(item_id, safe="")
        direct_url = (
            f"/Videos/{encoded_id}/stream?Static=true&MediaSourceId={encoded_id}"
            f"&PlaySessionId={quote(play_session_id, safe='')}"
            f"&api_key={quote(ticket, safe='')}"
        )
        # Jellyfin Media Player's native mpv plugin consumes MediaSource.Path
        # directly (without resolving relative paths through ApiClient).
        # Expose only the scoped ticket URL there, never the provider file path.
        native_player_url = f"{str(request.base_url).rstrip('/')}{direct_url}"
        if hls_session is not None:
            direct_url = (
                f"/Videos/{encoded_id}/hls/{play_session_id}/{hls_session.session_id}/master.m3u8"
                f"?PlaySessionId={quote(play_session_id, safe='')}&api_key={quote(ticket, safe='')}"
            )
            native_player_url = f"{str(request.base_url).rstrip('/')}{direct_url}"
        media_streams: list[dict[str, Any]] = []
        if presentation.video is not None:
            video = presentation.video
            media_streams.append({
                "Type": "Video", "Index": 0, "Codec": video.codec,
                "Width": video.width or None, "Height": video.height or None,
                "IsDefault": True,
            })
        for track in presentation.audio_tracks:
            audio_title = " - ".join(part for part in (
                track.language, track.role, track.codec,
            ) if part)
            audio_stream = {
                "Type": "Audio", "Index": track.stream_index,
                "Codec": track.codec, "Language": track.language,
                "DisplayTitle": audio_title or track.codec or "Audio",
                "Channels": track.channels or None,
            }
            if track.default is not None:
                audio_stream["IsDefault"] = track.default
            media_streams.append(audio_stream)
        for track in presentation.subtitle_tracks:
            subtitle_title = " - ".join(part for part in (
                track.language, track.role, track.codec,
            ) if part)
            subtitle_stream = {
                "Type": "Subtitle", "Index": track.stream_index,
                "Codec": track.codec, "Language": track.language,
                "DisplayTitle": subtitle_title or track.codec or "Subtitle",
                "IsExternal": False,
            }
            for field_name, evidence in (
                ("IsDefault", track.default),
                ("IsForced", track.forced),
                ("IsHearingImpaired", track.hearing_impaired),
            ):
                if evidence is not None:
                    subtitle_stream[field_name] = evidence
            media_streams.append(subtitle_stream)
        media_source = {
            "Id": item_id,
            "Name": str(item.get("title") or "Media"),
            "Container": media_path.suffix.lower().lstrip("."),
            "Protocol": "Http",
            "RequiredHttpHeaders": [],
            "Path": native_player_url,
            "Type": "Default",
            "IsRemote": False,
            "SupportsDirectPlay": direct_play,
            "SupportsDirectStream": False,
            "SupportsTranscoding": hls_session is not None,
            "RequiresOpening": False,
            "MediaStreams": media_streams,
            "RunTimeTicks": presentation.duration_ms * 10_000 if presentation.duration_ms is not None else None,
            # Jellyfin Web passes StreamUrl through to its selected player.
            # JMP's native MPV backend treats a relative URL as a local path,
            # so HLS playback must use the same absolute, ticket-scoped URL as
            # Path. Keep direct-stream compatibility URLs relative.
            "StreamUrl": native_player_url if hls_session is not None else direct_url,
            "DirectStreamUrl": direct_url,
        }
        return {
            "MediaSources": [media_source],
            "PlaySessionId": play_session_id,
            "ErrorCode": None,
        }

    @router.get("/Videos/{item_id}/stream")
    @router.get("/emby/Videos/{item_id}/stream")
    async def stream_video(item_id: str, request: Request) -> Response:
        context = getattr(request.state, "auth", None)
        if context is None or not context.user_id:
            raise HTTPException(401, "Authentication required")
        requested_media_source = request.query_params.get("MediaSourceId")
        if requested_media_source is not None and requested_media_source != item_id:
            raise HTTPException(404, "Media source is unavailable")
        ticket = getattr(request.state, "jellyfin_compat_stream_ticket", None)
        if ticket is not None:
            expected_offer_id = ticket["offer_id"]
            expected_grant_id = ticket["grant_id"]
        else:
            expected_offer_id = expected_grant_id = None
        result = await playback_source(
            request, context.user_id, item_id,
            expected_offer_id=expected_offer_id, expected_grant_id=expected_grant_id,
        )
        index, principal_scope, _adapter, _item, offer, grant, media_path, fd, size, digest, identity = result
        media_type = mimetypes.guess_type(media_path.name)[0] or "application/octet-stream"
        etag = f'"{digest}"'
        range_value = request.headers.get("range")
        if range_value and request.headers.get("if-range") not in (None, etag):
            range_value = None
        if range_value:
            if __package__:
                from .media_delivery import InvalidByteRange, parse_single_byte_range
            else:
                from media_delivery import InvalidByteRange, parse_single_byte_range
            try:
                byte_range = parse_single_byte_range(range_value, size)
            except InvalidByteRange as exc:
                os.close(fd)
                raise HTTPException(
                    416, "Requested byte range is not satisfiable",
                    headers={"Content-Range": f"bytes */{size}", "Accept-Ranges": "bytes"},
                ) from exc
            start, length, status_code = byte_range.start, byte_range.length, 206
            content_range = f"bytes {byte_range.start}-{byte_range.end}/{size}"
        else:
            start, length, status_code, content_range = 0, size, 200, None
        headers = {
            "Accept-Ranges": "bytes", "Content-Length": str(length),
            "ETag": etag, "Cache-Control": "private, no-store",
            "X-Content-Type-Options": "nosniff",
        }
        if content_range:
            headers["Content-Range"] = content_range
        access_token = getattr(request.state, "jellyfin_compat_token", "")

        async def content():
            offset, remaining = start, length
            try:
                while remaining:
                    credential_is_active = (
                        runtime.stream_ticket_is_active(ticket, item_id)
                        if ticket is not None
                        else bool(access_token and runtime.authorize(access_token) is not None)
                    )
                    if not credential_is_active or not index.offer_grant_is_active(
                        principal_scope, offer.offer_id, grant.grant_id, expected_offer=offer,
                    ) or not media_descriptor_is_stable(fd, identity, path=media_path):
                        return
                    block = await asyncio.to_thread(os.pread, fd, min(64 * 1024, remaining), offset)
                    if not block or not media_descriptor_is_stable(fd, identity, path=media_path):
                        return
                    offset += len(block)
                    remaining -= len(block)
                    yield block
            finally:
                os.close(fd)

        if __package__:
            from .media_delivery import media_descriptor_is_stable
        else:
            from media_delivery import media_descriptor_is_stable
        return StreamingResponse(
            content(), status_code=status_code, media_type=media_type, headers=headers,
        )

    @router.get("/Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path:path}")
    @router.get("/emby/Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path:path}")
    async def stream_hls_asset(
        item_id: str, play_session_id: str, hls_session_id: str,
        asset_path: str, request: Request,
    ) -> Response:
        context = getattr(request.state, "auth", None)
        ticket = getattr(request.state, "jellyfin_compat_stream_ticket", None)
        if context is None or ticket is None or context.user_id != ticket["user_id"]:
            raise HTTPException(401, "A scoped playback ticket is required")
        if not runtime.playback_session_is_active_for_ticket(play_session_id, item_id, ticket):
            raise HTTPException(404, "Playback session is unavailable")
        hls_id = runtime.hls_session_for_playback(play_session_id)
        if hls_id != hls_session_id:
            raise HTTPException(404, "HLS session is unavailable")
        index, principal_scope = scoped_catalog(request, context.user_id)
        if not re.fullmatch(r"(?:master\.m3u8|[0-9]{2,4}p/(?:index\.m3u8|segment_[0-9]{5}\.ts))", asset_path):
            raise HTTPException(404, "HLS asset is unavailable")
        try:
            session = index.get_hls_session(hls_session_id, principal_scope)
            if (
                session is None or session.offer_id != ticket["offer_id"]
                or session.grant_id != ticket["grant_id"]
                or not index.offer_grant_is_active(
                    principal_scope, session.offer_id, session.grant_id,
                    expected_offer=session.offer,
                )
            ):
                raise HTTPException(404, "HLS playback grant is unavailable")
            if __package__:
                from .media_hls import configured_hls_root
            else:
                from media_hls import configured_hls_root
            root = configured_hls_root()
            package_info = session.package_root.lstat()
            if not stat.S_ISDIR(package_info.st_mode) or package_info.st_mode & 0o077:
                raise HTTPException(404, "HLS package is unavailable")
            package_root = session.package_root.resolve(strict=True)
            if root is None or package_root.parent != root or package_root.name != hls_session_id:
                raise HTTPException(404, "HLS package is unavailable")
            target = package_root.joinpath(*asset_path.split("/"))
            if not target.resolve(strict=True).is_relative_to(package_root):
                raise HTTPException(404, "HLS asset is outside its package")
            info = target.lstat()
            if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077 or info.st_size <= 0:
                raise HTTPException(404, "HLS asset is unavailable")
            fd = os.open(target, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
            opened = os.fstat(fd)
            if (opened.st_dev, opened.st_ino, opened.st_size) != (info.st_dev, info.st_ino, info.st_size):
                os.close(fd)
                raise HTTPException(404, "HLS asset changed while opening")
            if asset_path.endswith(".m3u8"):
                try:
                    body = os.read(fd, min(info.st_size + 1, 1024 * 1024 + 1))
                finally:
                    os.close(fd)
                if len(body) != info.st_size or info.st_size > 1024 * 1024:
                    raise HTTPException(404, "HLS playlist is unavailable")
                prefix = f"/Videos/{quote(item_id, safe='')}/hls/{play_session_id}/{hls_session_id}/"
                query = f"?api_key={quote(request.query_params.get('api_key', ''), safe='')}&PlaySessionId={quote(play_session_id, safe='')}"
                lines = body.decode("utf-8").splitlines()
                rewritten = []
                for line in lines:
                    stripped = line.strip()
                    if stripped and not stripped.startswith("#"):
                        resolved_asset = (
                            stripped if "/" in stripped
                            else (asset_path.rsplit("/", 1)[0] + "/" + stripped if "/" in asset_path else stripped)
                        )
                        if not re.fullmatch(
                            r"[0-9]{2,4}p/(?:index\.m3u8|segment_[0-9]{5}\.ts)",
                            resolved_asset,
                        ):
                            raise HTTPException(404, "HLS playlist contains an unsafe reference")
                        line = prefix + resolved_asset + query
                    rewritten.append(line)
                return Response("\n".join(rewritten) + "\n", media_type="application/vnd.apple.mpegurl", headers={"Cache-Control": "private, no-store"})

            async def content():
                offset = 0
                try:
                    while offset < info.st_size:
                        if (
                            not runtime.stream_ticket_is_active(ticket, item_id)
                            or not runtime.playback_session_is_active_for_ticket(play_session_id, item_id, ticket)
                            or not index.offer_grant_is_active(
                                principal_scope, session.offer_id, session.grant_id,
                                expected_offer=session.offer,
                            )
                        ):
                            return
                        block = await asyncio.to_thread(os.pread, fd, min(64 * 1024, info.st_size - offset), offset)
                        if not block:
                            return
                        offset += len(block)
                        yield block
                finally:
                    os.close(fd)
            return StreamingResponse(
                content(), media_type="video/mp2t",
                headers={"Content-Length": str(info.st_size), "Cache-Control": "private, no-store"},
            )
        except HTTPException:
            raise
        except (OSError, sqlite3.Error, ValueError, RuntimeError) as exc:
            raise HTTPException(404, "HLS asset is unavailable") from exc

    def require_playback_session(
        request: Request, body: JellyfinSessionEvent,
    ) -> tuple[dict[str, Any], Any, str]:
        context = getattr(request.state, "auth", None)
        token = getattr(request.state, "jellyfin_compat_token", "")
        if context is None or not token or context.auth_method != "jellyfin-compat":
            raise HTTPException(401, "MediaBrowser session token is required")
        session = runtime.playback_session(body.play_session_id, context.user_id, token)
        if session is None or session["item_id"] != body.item_id:
            raise HTTPException(404, "Playback session is unavailable")
        index, principal_scope = scoped_catalog(request, context.user_id)
        identity = runtime.resolve_compat_item_id(context.user_id, principal_scope, body.item_id)
        if identity is None:
            raise HTTPException(404, "Playback item is unavailable")
        provider, provider_item_id = identity
        if __package__:
            from .media_index import CatalogError
        else:
            from media_index import CatalogError
        try:
            authorized = index.authorize_delivery_offer(principal_scope, session["offer_id"])
            if (
                authorized is None or authorized[1].grant_id != session["grant_id"]
                or authorized[0].provider != provider
                or authorized[0].provider_item_id != provider_item_id
                or not index.offer_grant_is_active(
                    principal_scope, session["offer_id"], session["grant_id"],
                    expected_offer=authorized[0],
                )
            ):
                raise HTTPException(403, "Playback session grant is no longer active")
        except HTTPException:
            raise
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Playback session authorization is unavailable") from exc
        return session, index, principal_scope

    @router.get("/Sessions")
    @router.get("/emby/Sessions")
    async def get_sessions(request: Request) -> list[dict[str, Any]]:
        context = getattr(request.state, "auth", None)
        token = getattr(request.state, "jellyfin_compat_token", "")
        if context is None or not token:
            raise HTTPException(401, "Authentication required")
        index, principal_scope = scoped_catalog(request, context.user_id)
        sessions = []
        for session in runtime.active_playback_sessions(context.user_id, token):
            identity = runtime.resolve_compat_item_id(
                context.user_id, principal_scope, session["item_id"],
            )
            if identity is None:
                continue
            provider, provider_item_id = identity
            try:
                authorized = index.authorize_delivery_offer(principal_scope, session["offer_id"])
            except (OSError, sqlite3.Error, ValueError):
                continue
            if (
                authorized is None or authorized[1].grant_id != session["grant_id"]
                or authorized[0].provider != provider
                or authorized[0].provider_item_id != provider_item_id
            ):
                continue
            item = index.get_catalog_item(principal_scope, provider, provider_item_id)
            if item is None:
                continue
            sessions.append({
                "Id": session["session_id"],
                "PlaySessionId": session["session_id"],
                "UserId": context.user_id,
                "DeviceId": session["device_id"],
                "DeviceName": session["device_name"],
                "NowPlayingItem": item_document(context.user_id, principal_scope, index, item),
                "PlayState": {
                    "PositionTicks": session["position_ticks"],
                    "IsPaused": bool(session["is_paused"]),
                    "CanSeek": True,
                },
            })
        return sessions

    @router.post("/Sessions/Playing", status_code=204)
    @router.post("/emby/Sessions/Playing", status_code=204)
    async def session_playing(body: JellyfinSessionEvent, request: Request) -> Response:
        require_playback_session(request, body)
        context = request.state.auth
        token = request.state.jellyfin_compat_token
        if not runtime.update_playback_session(
            body.play_session_id, context.user_id, token,
            position_ticks=body.position_ticks, is_paused=body.is_paused, start=True,
        ):
            raise HTTPException(409, "Playback session is no longer active")
        return Response(status_code=204, headers={"X-Ozma-Progress-Mode": "provider-read-only"})

    @router.post("/Sessions/Playing/Progress", status_code=204)
    @router.post("/emby/Sessions/Playing/Progress", status_code=204)
    async def session_progress(body: JellyfinSessionEvent, request: Request) -> Response:
        require_playback_session(request, body)
        context = request.state.auth
        token = request.state.jellyfin_compat_token
        if not runtime.update_playback_session(
            body.play_session_id, context.user_id, token,
            position_ticks=body.position_ticks, is_paused=body.is_paused, start=True,
        ):
            raise HTTPException(409, "Playback session is no longer active")
        return Response(status_code=204, headers={"X-Ozma-Progress-Mode": "provider-read-only"})

    @router.post("/Sessions/Playing/Stopped", status_code=204)
    @router.post("/emby/Sessions/Playing/Stopped", status_code=204)
    async def session_stopped(body: JellyfinSessionEvent, request: Request) -> Response:
        context = getattr(request.state, "auth", None)
        token = getattr(request.state, "jellyfin_compat_token", "")
        if context is None or not token or context.auth_method != "jellyfin-compat":
            raise HTTPException(401, "MediaBrowser session token is required")
        session = runtime.playback_session(body.play_session_id, context.user_id, token)
        if session is None or session["item_id"] != body.item_id:
            raise HTTPException(404, "Playback session is unavailable")
        if not runtime.stop_playback_session(body.play_session_id, context.user_id, token):
            raise HTTPException(409, "Playback session is no longer active")
        hls_session_id = runtime.clear_hls_session(body.play_session_id)
        if hls_session_id:
            try:
                index, principal_scope = scoped_catalog(request, context.user_id)
                stale = index.discard_hls_session(hls_session_id, principal_scope=principal_scope)
                if stale is not None:
                    if __package__:
                        from .media_hls import configured_hls_root, remove_hls_package
                    else:
                        from media_hls import configured_hls_root, remove_hls_package
                    root = configured_hls_root()
                    if root is not None and stale.parent == root and stale.name == hls_session_id:
                        remove_hls_package(root, stale)
            except (OSError, sqlite3.Error, ValueError, RuntimeError):
                # The durable expiry cleanup reclaims packages if an immediate
                # stop cleanup encounters a transient storage error.
                pass
        return Response(status_code=204, headers={"X-Ozma-Progress-Mode": "provider-read-only"})

    @router.get("/Items/{item_id}/Images/{image_type}")
    @router.get("/Items/{item_id}/Images/{image_type}/{image_index}")
    @router.get("/emby/Items/{item_id}/Images/{image_type}")
    @router.get("/emby/Items/{item_id}/Images/{image_type}/{image_index}")
    async def item_artwork(
        item_id: str, image_type: str, request: Request, image_index: int = 0,
    ) -> Response:
        context = getattr(request.state, "auth", None)
        if context is None or not context.user_id:
            raise HTTPException(401, "Authentication required")
        index, principal_scope = scoped_catalog(request, context.user_id)
        identity = runtime.resolve_compat_item_id(context.user_id, principal_scope, item_id)
        if identity is None:
            raise HTTPException(404, "Artwork is unavailable")
        provider, provider_item_id = identity
        if provider != "jellyfin":
            raise HTTPException(404, "Artwork is unavailable")
        try:
            artwork = index.get_migration_artwork(
                principal_scope, "item", provider_item_id, image_type, image_index,
            )
        except ValueError as exc:
            raise HTTPException(422, "Artwork identity is invalid") from exc
        if artwork is None:
            raise HTTPException(404, "Artwork is unavailable")
        root_value = os.environ.get("OZMA_MEDIA_ARTWORK_ROOT", "").strip()
        root = Path(root_value).expanduser() if root_value else None
        if root is None or not root.is_absolute():
            raise HTTPException(503, "Media artwork storage is not configured")
        relative = Path(artwork["relative_path"])
        if relative.is_absolute() or ".." in relative.parts or "\\" in artwork["relative_path"]:
            raise HTTPException(503, "Stored artwork reference is invalid")
        descriptor = None
        try:
            root_info = root.lstat()
            if not stat.S_ISDIR(root_info.st_mode) or stat.S_ISLNK(root_info.st_mode) or root_info.st_mode & 0o077:
                raise OSError("unsafe artwork root")
            canonical_root = root.resolve(strict=True)
            path = canonical_root.joinpath(*relative.parts)
            if not path.resolve(strict=True).is_relative_to(canonical_root):
                raise OSError("artwork path escapes its private root")
            descriptor = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
            info = os.fstat(descriptor)
            if not stat.S_ISREG(info.st_mode) or info.st_size != artwork["size_bytes"] or info.st_size > 8 * 1024 * 1024:
                raise OSError("artwork file size or type changed")
            chunks = []
            remaining = info.st_size
            while remaining:
                chunk = os.read(descriptor, min(64 * 1024, remaining))
                if not chunk:
                    raise OSError("artwork file ended early")
                chunks.append(chunk)
                remaining -= len(chunk)
            content = b"".join(chunks)
            if hashlib.sha256(content).hexdigest() != artwork["sha256"]:
                raise OSError("artwork digest changed")
        except OSError as exc:
            raise HTTPException(503, "Media artwork is unavailable") from exc
        finally:
            if descriptor is not None:
                os.close(descriptor)
        return Response(
            content=content, media_type=artwork["content_type"],
            headers={
                "Cache-Control": "private, max-age=3600",
                "ETag": f'"{artwork["sha256"]}"',
                "X-Content-Type-Options": "nosniff",
            },
        )

    @router.post("/Sessions/Logout", status_code=204)
    @router.post("/emby/Sessions/Logout", status_code=204)
    async def logout(request: Request) -> Response:
        token = getattr(request.state, "jellyfin_compat_token", "")
        if token:
            runtime.revoke(token)
        return Response(status_code=204)

    return router
