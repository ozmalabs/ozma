"""OzmaMedia catalogue projection. No provider I/O, playback state or grants."""
from dataclasses import asdict, dataclass
from enum import StrEnum


@dataclass(frozen=True)
class MediaId:
    source: str
    kind: str
    id: str

    def __post_init__(self):
        if not all(isinstance(v, str) and v.strip() for v in (self.source, self.kind, self.id)):
            raise ValueError('Incomplete media identity')


class AssociationKind(StrEnum):
    EDITION = 'edition'
    REPRESENTATION = 'representation'
    ARTWORK = 'artwork'
    SUBTITLE = 'subtitle'
    AUDIO = 'audio'
    RELATED = 'related'
    SOURCE = 'source'
    SERIES = 'series'


@dataclass(frozen=True)
class MediaAssociation:
    kind: AssociationKind
    provenance: MediaId
    target: MediaId

    def __post_init__(self):
        if not isinstance(self.kind, AssociationKind):
            raise ValueError('Unknown association kind')


@dataclass(frozen=True)
class MediaMetadata:
    provenance: MediaId
    kind: str
    value: str | int

    def __post_init__(self):
        if self.kind in ('title', 'description', 'genre', 'language', 'show_title'):
            if isinstance(self.value, str) and self.value.strip():
                return
        elif self.kind in ('year', 'season', 'episode'):
            if type(self.value) is int and 0 <= self.value < 2**(16 if self.kind == 'year' else 32):
                return
        raise ValueError('Invalid media metadata')


@dataclass(frozen=True)
class OzmaMedia:
    identity: MediaId
    metadata: tuple[MediaMetadata, ...]
    associations: tuple[MediaAssociation, ...] = ()

    def visible_to(self, visible: set[MediaId]):
        if self.identity not in visible:
            return None
        return {
            'identity': asdict(self.identity),
            'metadata': [asdict(m) for m in self.metadata if m.provenance in visible],
            'associations': [asdict(a) for a in self.associations
                             if a.provenance in visible and a.target in visible],
        }

    @classmethod
    def from_provider(cls, identity, title, year, raw, *, series=None, associations=()):
        """Extract only known catalogue facts. Never copy raw paths, URLs or user data."""
        facts = []
        links = list(associations)

        def fact(kind, value, origin=identity):
            try:
                facts.append(MediaMetadata(origin, kind, value))
            except ValueError:
                pass  # An absent or malformed optional field supplies no evidence.

        fact('title', title)
        fact('year', year)
        fact('description', raw.get('Overview'))
        fact('language', raw.get('OriginalLanguage'))
        if isinstance(raw.get('Genres'), list):
            for genre in raw['Genres']:
                fact('genre', genre)
        if identity.kind == 'episode':
            fact('season', raw.get('ParentIndexNumber', raw.get('season')))
            fact('episode', raw.get('IndexNumber', raw.get('episode')))
            if series is None:
                sid = raw.get('SeriesId')
                if isinstance(sid, str) and sid.strip():
                    series = MediaId(identity.source, 'series', sid)
            if series is not None:
                if series.kind != 'series' or series.source != identity.source:
                    raise ValueError('Mismatched series identity')
                links.append(MediaAssociation(AssociationKind.SERIES, identity, series))
                fact('show_title', raw.get('SeriesName', raw.get('showtitle')), series)
        return cls(identity, tuple(facts), tuple(links))

    @classmethod
    def from_index(cls, index, principal_scope, identity, *, associations=()):
        """Resolve a fresh per-viewer projection, including independent link checks."""
        def lookup(key):
            row = index.get_catalog_item(principal_scope, key.source, key.id)
            if row and row['media_type'] == key.kind and row['principal_scope'] == principal_scope:
                return row
            return None

        row = lookup(identity)
        if row is None:
            return None
        metadata = row['metadata']
        media = cls.from_provider(identity, metadata.get('Name', row['title']),
                                  metadata.get('ProductionYear', row['release_year']), metadata,
                                  associations=associations)
        references = {a.target for a in media.associations} | {a.provenance for a in media.associations}
        references.update(m.provenance for m in media.metadata)
        visible = {identity} | {key for key in references - {identity} if lookup(key)}
        return media.visible_to(visible)
