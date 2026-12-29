"""Host-local featured artwork and chapter previews with scoped random handles."""
from collections import OrderedDict
from contextlib import contextmanager
from dataclasses import dataclass
import re
import secrets
import sqlite3
from threading import Lock
from time import monotonic

from .media_presentation import FEATURE_ROLES, _caption, _feature_candidates, _preview
from .ozma_media import AssociationKind, MediaId
from .ozma_media_links import MediaLink, TimelineCue


@dataclass(frozen=True)
class _Entry:
    subject: MediaId
    cue: TimelineCue | None
    link: MediaLink
    revision: str
    expires: float
    png: bytes


class MediaPreviewAssets:
    """One instance per host. Both callbacks take (scope, subject, chapter,
    image, image_source_revision). authorize must return True for current access;
    read_asset must return local bytes for that exact revision or None. Supply
    authenticated scope and subject identity on both calls. For a direct
    featured still, chapter is None; grant that separately from chapter access.

    At most 16 PNGs (4 MiB) per viewer, 16 viewers, fixed lifetime. Expired
    entries are swept on access. Repository reads revalidate the full chain,
    including provenance and the revisions pinned by each reviewed link.
    """
    PER_VIEWER = 16
    VIEWERS = 16

    def __init__(self, index, repository, *, authorize, read_asset, ttl_seconds=300,
                 clock=monotonic):
        if not 0 < ttl_seconds <= 3600:
            raise ValueError('Invalid preview lifetime')
        self._index = index
        self._repo = repository
        self._authorize = authorize
        self._read = read_asset
        self._ttl = ttl_seconds
        self._clock = clock
        self._viewers = OrderedDict()
        self._lock = Lock()

    def _sweep(self):
        now = self._clock()
        for scope, entries in list(self._viewers.items()):
            for key, entry in list(entries.items()):
                if entry.expires <= now:
                    del entries[key]
            if not entries:
                del self._viewers[scope]

    def _current(self, scope, entry):
        chapter = entry.cue.target if entry.cue else None
        image = entry.link.association.target
        return (self._authorize(scope, entry.subject, chapter, image, entry.revision) is True
                and entry.link in self._repo.links(scope, chapter or entry.subject)
                and (entry.cue is None or entry.cue in self._repo.timeline(
                    scope, entry.subject, entry.cue.start_ms)))

    def _load(self, scope, subject, cue, link):
        image = link.association.target
        row = self._index.get_catalog_item(scope, image.source, image.id)
        if not row or row['freshness'] != 'fresh' or row['media_type'] != 'image':
            return None
        revision = row['source_revision']
        args = scope, subject, cue.target if cue else None, image, revision
        if self._authorize(*args) is not True:
            return None
        try:
            preview = _preview(self._read(*args), link.role.value)
        except (LookupError, OSError):
            return None
        if not preview:
            return None
        png, accent = preview
        entry = _Entry(subject, cue, link, revision, self._clock() + self._ttl, png)
        if self._current(scope, entry):
            return entry, accent

    def prepare_feature(self, scope, subject, *, roles=FEATURE_ROLES):
        """Return one admitted still's display fields, or None."""
        if not isinstance(scope, str) or not scope.strip() or not isinstance(subject, MediaId):
            return None
        try:
            view, links = _feature_candidates(self._index, self._repo, scope, subject, roles)
            for link in links:
                loaded = self._load(scope, subject, None, link)
                if loaded:
                    entry, accent = loaded
                    token = secrets.token_hex(32)
                    if self._store(scope, {token: entry}):
                        return dict(asset=token, role=link.role.value, accent=accent,
                                    caption=_caption(view))
        except (LookupError, ValueError, OSError, sqlite3.Error):
            return None
        return None

    def prepare(self, scope, subject, duration_seconds):
        if (not isinstance(scope, str) or not scope.strip() or not isinstance(subject, MediaId)
                or type(duration_seconds) not in (int, float)
                or not 0 < duration_seconds < 2**63 / 1000):
            return []
        pending = {}
        attempts = 0
        try:
            for cue in self._repo.timeline(scope, subject)[:64]:
                if len(pending) >= self.PER_VIEWER or attempts >= 32:
                    break
                # The display has one thumbnail at a time. Prefer the first
                # eligible interval in the repository's stable timeline order.
                if (cue.kind != 'chapter' or cue.end_ms > duration_seconds * 1000
                        or any(entry.cue.end_ms > cue.start_ms for entry in pending.values())):
                    continue
                for link in self._repo.links(scope, cue.target)[:12]:
                    if attempts >= 32:
                        break
                    image = link.association.target
                    if link.association.kind != AssociationKind.ARTWORK or image.kind != 'image':
                        continue
                    attempts += 1
                    loaded = self._load(scope, subject, cue, link)
                    if loaded:
                        pending[secrets.token_hex(32)] = loaded[0]
                        break
        except (LookupError, ValueError, OSError, sqlite3.Error):
            return []

        return [dict(start_ms=e.cue.start_ms, end_ms=e.cue.end_ms, asset=k)
                for k, e in self._store(scope, pending).items()]

    def _store(self, scope, pending):
        with self._lock:
            self._sweep()
            now = self._clock()
            pending = {k: v for k, v in pending.items() if v.expires > now}
            if not pending:
                return {}
            entries = self._viewers.setdefault(scope, OrderedDict())
            self._viewers.move_to_end(scope)
            entries.update(pending)
            while len(entries) > self.PER_VIEWER:
                entries.popitem(last=False)
            if len(self._viewers) > self.VIEWERS:
                self._viewers.popitem(last=False)
        return pending

    def resolve(self, scope, subject, asset):
        if (not isinstance(scope, str) or not isinstance(subject, MediaId)
                or type(asset) is not str or not re.fullmatch('[0-9a-f]{64}', asset)):
            return None
        with self._lock:
            self._sweep()
            entry = self._viewers.get(scope, {}).get(asset)
        if entry is None or entry.subject != subject:
            return None
        try:
            allowed = self._current(scope, entry)
        except (LookupError, ValueError, OSError, sqlite3.Error):
            allowed = False
        with self._lock:
            entries = self._viewers.get(scope, {})
            if entries.get(asset) is entry:
                if allowed and self._clock() < entry.expires:
                    return entry.png
                del entries[asset]
        return None


@contextmanager
def review_fixture(*, scope='review', subject=None, duration_seconds=60):
    """Yield (assets, scope, subject) with direct backdrop/cover and three chapters."""
    from io import BytesIO
    from pathlib import Path
    from tempfile import TemporaryDirectory
    from PIL import Image
    from .media_index import MediaIndex, ProviderMediaItem
    from .ozma_media import MediaAssociation
    from .ozma_media_links import MediaLinkRepository

    subject = subject or MediaId('fixture', 'movie', 'review')
    with TemporaryDirectory() as root:
        index = MediaIndex(Path(root) / 'catalog.db')
        repo = MediaLinkRepository(Path(root) / 'links.db', index,
                                   can_edit=lambda viewer, key: viewer == scope)
        grants = {}
        revisions = {}

        def register(key):
            revisions[key] = 'r1'
            metadata = {'ProductionYear': 2026, 'Genres': ['Nature']} if key == subject else {}
            item = ProviderMediaItem(key.source, key.id, scope, 'Review', key.kind, 'r1', metadata)
            index.sync(key.source, scope, [item], cursor='c', completed=True, full_scan=False)

        register(subject)
        for n, color in enumerate(('navy', 'teal', 'maroon')):
            chapter = MediaId('chapters', 'chapter', str(n))
            image = MediaId('images', 'image', str(n))
            register(chapter)
            register(image)
            link = repo.add(scope, subject, MediaAssociation(AssociationKind.RELATED, subject, chapter),
                            expected_revisions=revisions)
            repo.add_cue(scope, subject, link.link_id, kind='chapter',
                         start_ms=int(duration_seconds * 1000 * n / 3),
                         end_ms=int(duration_seconds * 1000 * (n + 1) / 3))
            repo.add(scope, chapter, MediaAssociation(AssociationKind.ARTWORK, chapter, image),
                     role='thumbnail', expected_revisions=revisions)
            out = BytesIO()
            Image.new('RGB', (320, 180), color).save(out, 'PNG')
            grants[scope, subject, chapter, image, 'r1'] = out.getvalue()
            if n < 2:
                repo.add(scope, subject, MediaAssociation(AssociationKind.ARTWORK, subject, image),
                         role=('cover', 'backdrop')[n], expected_revisions=revisions)
                grants[scope, subject, None, image, 'r1'] = out.getvalue()
        yield MediaPreviewAssets(index, repo, authorize=lambda *args: args in grants,
                                 read_asset=lambda *args: grants.get(args)), scope, subject

@contextmanager
def feature_review_fixture(**options):
    """Expose the temporary catalogue alongside the shared review asset store."""
    with review_fixture(**options) as (assets, scope, subject):
        yield assets._index, assets._repo, assets, scope, subject
