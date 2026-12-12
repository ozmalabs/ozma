# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Durable, provider-neutral catalog observations with explicit viewer scopes.

This index stores observations, not media bytes or provider credentials. It does
not infer cross-provider identity from titles; reconciliation requires a
provider item identity and preserves ambiguity until a separate matcher has
evidence to link records.
"""

from __future__ import annotations

from contextlib import closing
from dataclasses import dataclass
from datetime import datetime, timezone
from enum import StrEnum
import json
import os
from pathlib import Path
import sqlite3
from typing import Any, Iterable


class CatalogError(RuntimeError):
    """The local catalog cannot safely record or return an observation."""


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


class MediaIndex:
    """SQLite catalog with transactional sync and exact principal scoping.

    Callers must authorize ``principal_scope`` before using search or sync.
    This persistence layer enforces scope equality, but is not itself an
    authorization decision point.
    """

    def __init__(self, path: str | Path) -> None:
        self.path = Path(path)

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
            db = sqlite3.connect(self.path, timeout=10)
            db.execute("PRAGMA foreign_keys=ON")
            db.execute("PRAGMA busy_timeout=10000")
            db.executescript("""
                CREATE TABLE IF NOT EXISTS provider_media_items (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    provider_item_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    media_type TEXT NOT NULL,
                    release_year INTEGER,
                    provider_ids TEXT NOT NULL,
                    raw_reference TEXT NOT NULL,
                    source_revision TEXT NOT NULL,
                    observed_at TEXT NOT NULL,
                    freshness TEXT NOT NULL CHECK(freshness IN ('fresh','stale','unknown')),
                    PRIMARY KEY(provider, principal_scope, provider_item_id)
                );
                CREATE INDEX IF NOT EXISTS provider_media_title_idx
                    ON provider_media_items(principal_scope, title COLLATE NOCASE);
                CREATE TABLE IF NOT EXISTS media_sync_state (
                    provider TEXT NOT NULL,
                    principal_scope TEXT NOT NULL,
                    cursor TEXT,
                    completed_at TEXT,
                    checked_at TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN ('complete','incomplete','unavailable','revoked')),
                    error TEXT,
                    PRIMARY KEY(provider, principal_scope)
                );
            """)
            return db
        except (OSError, sqlite3.Error) as exc:
            raise CatalogError("Catalog database schema could not be initialized.") from exc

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
        print("INDEX SYNC ENTER")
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
        print("INDEX CONNECT")
        with closing(self._connect()) as db, db:
            print("INDEX CONNECTED")
            db.execute("BEGIN IMMEDIATE")
            for item in batch:
                db.execute("""
                    INSERT INTO provider_media_items VALUES (?,?,?,?,?,?,?,?,?,?,?)
                    ON CONFLICT(provider, principal_scope, provider_item_id) DO UPDATE SET
                        title=excluded.title, media_type=excluded.media_type,
                        release_year=excluded.release_year, provider_ids=excluded.provider_ids,
                        raw_reference=excluded.raw_reference, source_revision=excluded.source_revision,
                        observed_at=excluded.observed_at, freshness='fresh'
                """, (
                    item.provider, item.principal_scope, item.provider_item_id,
                    item.title, item.media_type, item.release_year,
                    json.dumps(item.provider_ids or {}, sort_keys=True),
                    json.dumps(item.raw_reference, sort_keys=True), item.source_revision,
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
                    db.executemany(
                        "UPDATE provider_media_items SET freshness='stale' "
                        "WHERE provider=? AND principal_scope=? AND provider_item_id=?",
                        [(provider, principal_scope, item_id) for item_id in missing],
                    )
                    stale_marked = len(missing)
            state = "complete" if completed else "incomplete"
            db.execute("""
                INSERT INTO media_sync_state VALUES (?,?,?,?,?,?,NULL)
                ON CONFLICT(provider, principal_scope) DO UPDATE SET
                    cursor=excluded.cursor, completed_at=CASE WHEN excluded.state='complete'
                        THEN excluded.checked_at ELSE media_sync_state.completed_at END,
                    checked_at=excluded.checked_at, state=excluded.state, error=NULL
            """, (provider, principal_scope, cursor, checked if completed else None, checked, state))
        print("INDEX RETURN")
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
            db.execute(
                "UPDATE provider_media_items SET freshness='unknown' "
                "WHERE provider=? AND principal_scope=? AND freshness='fresh'",
                (provider, principal_scope),
            )
            db.execute("""
                INSERT INTO media_sync_state VALUES (?,?,NULL,NULL,?,?,?)
                ON CONFLICT(provider, principal_scope) DO UPDATE SET
                    checked_at=excluded.checked_at, state=excluded.state,
                    error=excluded.error
            """, (provider, principal_scope, checked, state,
                  "credential_revoked" if revoked else "provider_unavailable"))

    def search(
        self, principal_scope: str, query: str, *, provider: str | None = None,
        include_stale: bool = True,
    ) -> list[dict[str, Any]]:
        """Search one already-authorized principal projection; never merge matches."""
        if not principal_scope.strip() or not query.strip():
            return []
        clauses = ["principal_scope=?", "title LIKE ? ESCAPE '\\'"]
        params: list[Any] = [principal_scope, "%" + query.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_") + "%"]
        if provider is not None:
            clauses.append("provider=?")
            params.append(provider)
        if not include_stale:
            clauses.append("freshness='fresh'")
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT provider,provider_item_id,principal_scope,title,media_type,release_year,"
                "provider_ids,raw_reference,source_revision,observed_at,freshness "
                "FROM provider_media_items WHERE " + " AND ".join(clauses)
                + " ORDER BY title COLLATE NOCASE,provider,provider_item_id", params,
            ).fetchall()
        return [
            {
                "provider": row[0], "provider_item_id": row[1], "principal_scope": row[2],
                "title": row[3], "media_type": row[4], "release_year": row[5],
                "provider_ids": json.loads(row[6]), "raw_reference": json.loads(row[7]),
                "source_revision": row[8], "observed_at": row[9], "freshness": row[10],
            }
            for row in rows
        ]

    def sync_state(self, provider: str, principal_scope: str) -> dict[str, Any] | None:
        with closing(self._connect()) as db:
            row = db.execute(
                "SELECT cursor,completed_at,checked_at,state,error FROM media_sync_state "
                "WHERE provider=? AND principal_scope=?", (provider, principal_scope),
            ).fetchone()
        if row is None:
            return None
        return dict(zip(("cursor", "completed_at", "checked_at", "state", "error"), row))
