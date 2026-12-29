"""Viewer-local catalogue links. The host supplies authenticated scopes and policy.

Never bind the edit policy to request fields. Without a policy the repository
is read-only. Links are catalogue evidence, never access or delivery grants.
"""
from collections.abc import Callable, Mapping
from contextlib import closing
from dataclasses import dataclass
from enum import StrEnum
import json
import os
from pathlib import Path
import sqlite3

from .media_index import MediaIndex
from .ozma_media import AssociationKind, MediaAssociation, MediaId


class ArtworkRole(StrEnum):
    POSTER = 'poster'
    BACKDROP = 'backdrop'
    COVER = 'cover'
    THUMBNAIL = 'thumbnail'


class CatalogueConflict(ValueError):
    """An endpoint is unavailable or no longer matches the reviewed revision."""


@dataclass(frozen=True)
class MediaLink:
    link_id: int
    association: MediaAssociation
    role: ArtworkRole | None


_CUE_KINDS = {
    AssociationKind.RELATED: 'chapter',
    AssociationKind.SUBTITLE: 'subtitle',
    AssociationKind.AUDIO: 'audio',
}


@dataclass(frozen=True)
class TimelineCue:
    kind: str
    start_ms: int
    end_ms: int
    link_id: int
    target: MediaId


def _milliseconds(value: int) -> int:
    if type(value) is not int or not 0 <= value < 2**63:
        raise ValueError('Expected nonnegative integer milliseconds')
    return value


def _validate_range(link_id, start_ms, end_ms):
    if type(link_id) is not int or not 0 < link_id < 2**63:
        raise ValueError('Invalid link ID')
    if _milliseconds(start_ms) >= _milliseconds(end_ms):
        raise ValueError('Expected a nonempty cue range')


def _key(identity: MediaId) -> str:
    if not isinstance(identity, MediaId):
        raise ValueError('Expected media identity')
    return json.dumps((identity.source, identity.kind, identity.id), separators=(',', ':'))


def _scope(scope: str) -> str:
    if not isinstance(scope, str) or not scope.strip():
        raise ValueError('Explicit viewer scope required')
    return scope


class MediaLinkRepository:
    def __init__(self, path: str | Path, index: MediaIndex, *,
                 can_edit: Callable[[str, MediaId], bool] | None = None):
        self._path = Path(path).absolute()
        self._index = index
        self._can_edit = can_edit
        if self._path.name == ':memory:':
            raise ValueError('A separate SQLite file is required')
        with closing(self._connect()) as db:
            db.execute('''CREATE TABLE IF NOT EXISTS ozma_media_links (
                link_id INTEGER PRIMARY KEY AUTOINCREMENT,
                scope TEXT NOT NULL, source TEXT NOT NULL, kind TEXT NOT NULL,
                provenance TEXT NOT NULL, target TEXT NOT NULL,
                role TEXT NOT NULL, revisions TEXT NOT NULL,
                UNIQUE(scope, source, kind, provenance, target, role)
            )''')
            db.execute('''CREATE TABLE IF NOT EXISTS ozma_media_cues (
                link_id INTEGER NOT NULL REFERENCES ozma_media_links(link_id) ON DELETE CASCADE,
                start_ms INTEGER NOT NULL CHECK(start_ms >= 0),
                end_ms INTEGER NOT NULL CHECK(end_ms > start_ms),
                PRIMARY KEY(link_id, start_ms, end_ms)
            ) WITHOUT ROWID''')

    def _connect(self):
        fd = os.open(self._path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        try:
            if os.path.samefile(self._path, self._index.path) or os.fstat(fd).st_mode & 0o077:
                raise ValueError('A separate private links file is required')
        finally:
            os.close(fd)
        db = sqlite3.connect(self._path, timeout=10)
        db.execute('PRAGMA foreign_keys = ON')
        return db

    def _authorize(self, scope, source):
        _scope(scope)
        _key(source)
        if self._can_edit is None or self._can_edit(scope, source) is not True:
            raise PermissionError('Media link edit denied')

    def _revision(self, scope, key):
        row = self._index.get_catalog_item(scope, key.source, key.id)
        if (row and row['principal_scope'] == scope and row['freshness'] == 'fresh'
                and row['provider'] == key.source and row['provider_item_id'] == key.id
                and row['media_type'] == key.kind):
            revision = row['source_revision']
            if isinstance(revision, str) and revision.strip():
                return revision
        return None

    def add(self, scope: str, source: MediaId, association: MediaAssociation, *,
            expected_revisions: Mapping[MediaId, str],
            role: ArtworkRole | str | None = None) -> MediaLink:
        """Pin the three reviewed identities. Re-review replaces a stale link ID."""
        self._authorize(scope, source)
        if not isinstance(association, MediaAssociation):
            raise ValueError('Expected media association')
        if association.kind == AssociationKind.ARTWORK:
            role = ArtworkRole(role)
        elif role is not None:
            raise ValueError('Only artwork has a role')
        keys = (source, association.provenance, association.target)
        identity = (scope, _key(source), association.kind.value, _key(association.provenance),
                    _key(association.target), role.value if role else '')
        expected = {key: expected_revisions.get(key) for key in keys}
        with closing(self._connect()) as db, db:
            db.execute('BEGIN IMMEDIATE')
            for key, revision in expected.items():
                if not revision or self._revision(scope, key) != revision:
                    raise CatalogueConflict('Catalogue review required')
            revisions = json.dumps([expected[key] for key in keys])
            existing = db.execute('''SELECT link_id, revisions FROM ozma_media_links
                WHERE scope=? AND source=? AND kind=? AND provenance=? AND target=? AND role=?''',
                identity).fetchone()
            if existing:
                if existing[1] == revisions:
                    return MediaLink(existing[0], association, role)
                db.execute('DELETE FROM ozma_media_links WHERE link_id=?', (existing[0],))
            cursor = db.execute('''INSERT INTO ozma_media_links
                (scope, source, kind, provenance, target, role, revisions) VALUES (?,?,?,?,?,?,?)''',
                (*identity, revisions))
            return MediaLink(cursor.lastrowid, association, role)

    def revoke(self, scope: str, source: MediaId, link_id: int) -> bool:
        """Remove even stale evidence by exact ID, without exposing hidden endpoints."""
        self._authorize(scope, source)
        if type(link_id) is not int or link_id <= 0:
            raise ValueError('Invalid link ID')
        with closing(self._connect()) as db, db:
            return db.execute('''DELETE FROM ozma_media_links
                WHERE scope=? AND source=? AND link_id=?''',
                (scope, _key(source), link_id)).rowcount == 1

    def _reviewed_link(self, scope, source, row, current):
        link_id, kind, origin, target, role, revisions = row
        keys = (source, MediaId(*json.loads(origin)), MediaId(*json.loads(target)))
        for key in keys:
            if key not in current:
                current[key] = self._revision(scope, key)
            if current[key] is None:
                return None
        if [current[key] for key in keys] != json.loads(revisions):
            return None
        association = MediaAssociation(AssociationKind(kind), keys[1], keys[2])
        return MediaLink(link_id, association, ArtworkRole(role) if role else None)

    def links(self, scope: str, source: MediaId) -> tuple[MediaLink, ...]:
        """Fresh links in insertion order. No catalogue cache survives this call."""
        with closing(self._connect()) as db:
            rows = db.execute('''SELECT link_id, kind, provenance, target, role, revisions
                FROM ozma_media_links WHERE scope=? AND source=? ORDER BY link_id''',
                (_scope(scope), _key(source))).fetchall()
        current = {}
        return tuple(link for row in rows
                     if (link := self._reviewed_link(scope, source, row, current)))

    def browse_links(self, scope, source, *, after=0, exact=None):
        """One bounded page of catalogue relationships, excluding timed assets.

        Cursors and link IDs remain host-local. A page of stale evidence can be
        empty even when later pages exist. Exact rechecks fence the current path.
        """
        params = [_scope(scope), _key(source)]
        query = '''SELECT link_id, kind, provenance, target, role, revisions
            FROM ozma_media_links AS l WHERE scope=? AND source=?
            AND kind IN ('related','series','source','edition','audio')
            AND NOT EXISTS (SELECT 1 FROM ozma_media_cues AS c WHERE c.link_id=l.link_id)'''
        query += ' AND link_id=?' if exact is not None else ' AND link_id>?'
        params.append(exact if exact is not None else after)
        with closing(self._connect()) as db:
            rows = db.execute(query + ' ORDER BY link_id LIMIT 9', params).fetchall()
        current = {}
        visible = tuple(link for row in rows[:8]
                        if (link := self._reviewed_link(scope, source, row, current)))
        return visible, rows[7][0] if len(rows) > 8 else None

    def add_cue(self, scope: str, source: MediaId, link_id: int, *,
                start_ms: int, end_ms: int, kind: str) -> TimelineCue:
        """Attach a half-open interval to one reviewed link, idempotently."""
        self._authorize(scope, source)
        _validate_range(link_id, start_ms, end_ms)
        if not isinstance(kind, str) or kind not in _CUE_KINDS.values():
            raise ValueError('Invalid cue kind')
        with closing(self._connect()) as db, db:
            db.execute('BEGIN IMMEDIATE')
            row = db.execute('''SELECT link_id, kind, provenance, target, role, revisions
                FROM ozma_media_links WHERE scope=? AND source=? AND link_id=?''',
                (scope, _key(source), link_id)).fetchone()
            link = self._reviewed_link(scope, source, row, {}) if row else None
            if link is None:
                raise CatalogueConflict('Catalogue review required')
            if _CUE_KINDS.get(link.association.kind) != kind:
                raise ValueError('Cue kind does not match link')
            db.execute('''INSERT INTO ozma_media_cues (link_id, start_ms, end_ms)
                VALUES (?,?,?) ON CONFLICT DO NOTHING''', (link_id, start_ms, end_ms))
            return TimelineCue(kind, start_ms, end_ms, link_id, link.association.target)

    def revoke_cue(self, scope: str, source: MediaId, link_id: int, *,
                   start_ms: int, end_ms: int) -> bool:
        """Remove one interval, including stale evidence, keeping the link."""
        self._authorize(scope, source)
        _validate_range(link_id, start_ms, end_ms)
        with closing(self._connect()) as db, db:
            return db.execute('''DELETE FROM ozma_media_cues WHERE start_ms=? AND end_ms=?
                AND link_id IN (SELECT link_id FROM ozma_media_links
                    WHERE scope=? AND source=? AND link_id=?)''',
                (start_ms, end_ms, scope, _key(source), link_id)).rowcount == 1

    def timeline(self, scope: str, source: MediaId,
                 position_ms: int | None = None) -> tuple[TimelineCue, ...]:
        """Fresh cues ordered by start, end and link ID, optionally at one instant."""
        params = (_scope(scope), _key(source))
        query = '''SELECT link_id, kind, provenance, target, role, revisions, start_ms, end_ms
            FROM ozma_media_links JOIN ozma_media_cues USING(link_id)
            WHERE scope=? AND source=?'''
        if position_ms is not None:
            query += ' AND start_ms <= ? AND end_ms > ?'
            params += (_milliseconds(position_ms), position_ms)
        with closing(self._connect()) as db:
            rows = db.execute(query + ' ORDER BY start_ms, end_ms, link_id', params).fetchall()
        current = {}
        reviewed = {}
        visible = []
        for *row, start, end in rows:
            link_id = row[0]
            if link_id not in reviewed:
                reviewed[link_id] = self._reviewed_link(scope, source, row, current)
            link = reviewed[link_id]
            if link and (kind := _CUE_KINDS.get(link.association.kind)):
                visible.append(TimelineCue(kind, start, end, link_id, link.association.target))
        return tuple(visible)

    def associations(self, scope: str, source: MediaId) -> tuple[MediaAssociation, ...]:
        """Pass directly as OzmaMedia.from_index(..., associations=...)."""
        return tuple(dict.fromkeys(link.association for link in self.links(scope, source)))

    def artwork(self, scope: str, source: MediaId, role: ArtworkRole | str) -> tuple[MediaId, ...]:
        role = ArtworkRole(role)
        return tuple(dict.fromkeys(link.association.target for link in self.links(scope, source)
                                   if link.role == role))
