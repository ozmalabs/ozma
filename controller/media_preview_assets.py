"""Host-local temporal previews. Only intervals and random handles leave the host."""
import base64
from collections import OrderedDict
from contextlib import contextmanager
from dataclasses import dataclass
import re
import secrets
import sqlite3
from threading import Lock
from time import monotonic

from .media_presentation import _preview
from .ozma_media import AssociationKind, MediaId
from .ozma_media_links import MediaLink, TimelineCue


@dataclass(frozen=True)
class _Entry:
    subject: MediaId
    cue: TimelineCue
    link: MediaLink
    revision: str
    expires: float
    png: bytes


class MediaPreviewAssets:
    """One instance per host. Both callbacks take (scope, subject, chapter,
    image, image_source_revision). authorize must return True for current access;
    read_asset must return local bytes for that exact revision or None. Supply
    authenticated scope and playback identity on both calls.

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
        chapter = entry.cue.target
        image = entry.link.association.target
        return (self._authorize(scope, entry.subject, chapter, image, entry.revision) is True
                and entry.link in self._repo.links(scope, chapter)
                and entry.cue in self._repo.timeline(scope, entry.subject, entry.cue.start_ms))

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
                    row = self._index.get_catalog_item(scope, image.source, image.id)
                    if not row or row['freshness'] != 'fresh' or row['media_type'] != 'image':
                        continue
                    revision = row['source_revision']
                    args = scope, subject, cue.target, image, revision
                    if self._authorize(*args) is not True:
                        continue
                    preview = _preview(self._read(*args), link.role.value)
                    if not preview:
                        continue
                    png = base64.b64decode(preview[0].partition(',')[2], validate=True)
                    entry = _Entry(subject, cue, link, revision, self._clock() + self._ttl, png)
                    if self._current(scope, entry):
                        pending[secrets.token_hex(32)] = entry
                        break
        except (LookupError, ValueError, OSError, sqlite3.Error):
            return []

        with self._lock:
            self._sweep()
            now = self._clock()
            pending = {k: v for k, v in pending.items() if v.expires > now}
            if not pending:
                return []
            entries = self._viewers.setdefault(scope, OrderedDict())
            self._viewers.move_to_end(scope)
            entries.update(pending)
            while len(entries) > self.PER_VIEWER:
                entries.popitem(last=False)
            if len(self._viewers) > self.VIEWERS:
                self._viewers.popitem(last=False)
        return [dict(start_ms=e.cue.start_ms, end_ms=e.cue.end_ms, asset=k)
                for k, e in pending.items()]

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
    """Yield (assets, scope, subject) backed solely by temporary review data."""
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
            item = ProviderMediaItem(key.source, key.id, scope, 'Review', key.kind, 'r1', {})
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
        yield MediaPreviewAssets(index, repo, authorize=lambda *args: args in grants,
                                 read_asset=lambda *args: grants.get(args)), scope, subject
