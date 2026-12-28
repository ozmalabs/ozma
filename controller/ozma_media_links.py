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

    def _connect(self):
        fd = os.open(self._path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        try:
            if os.path.samefile(self._path, self._index.path) or os.fstat(fd).st_mode & 0o077:
                raise ValueError('A separate private links file is required')
        finally:
            os.close(fd)
        return sqlite3.connect(self._path, timeout=10)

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

    def links(self, scope: str, source: MediaId) -> tuple[MediaLink, ...]:
        """Fresh links in insertion order. No catalogue cache survives this call."""
        with closing(self._connect()) as db:
            rows = db.execute('''SELECT link_id, kind, provenance, target, role, revisions
                FROM ozma_media_links WHERE scope=? AND source=? ORDER BY link_id''',
                (_scope(scope), _key(source))).fetchall()
        current = {}
        visible = []
        for link_id, kind, origin, target, role, revisions in rows:
            keys = (source, MediaId(*json.loads(origin)), MediaId(*json.loads(target)))
            for key in keys:
                if key not in current:
                    current[key] = self._revision(scope, key)
                if current[key] is None:
                    break
            else:
                if [current[key] for key in keys] == json.loads(revisions):
                    association = MediaAssociation(AssociationKind(kind), keys[1], keys[2])
                    visible.append(MediaLink(link_id, association, ArtworkRole(role) if role else None))
        return tuple(visible)

    def associations(self, scope: str, source: MediaId) -> tuple[MediaAssociation, ...]:
        """Pass directly as OzmaMedia.from_index(..., associations=...)."""
        return tuple(dict.fromkeys(link.association for link in self.links(scope, source)))

    def artwork(self, scope: str, source: MediaId, role: ArtworkRole | str) -> tuple[MediaId, ...]:
        role = ArtworkRole(role)
        return tuple(dict.fromkeys(link.association.target for link in self.links(scope, source)
                                   if link.role == role))
