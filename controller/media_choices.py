"""Viewer choices for reviewed catalogue paths. No playback or activation effects.

Keep one MediaChoices instance on the host. Supply authenticated scope, subject,
request and clock on BOTH calls. Only project() output crosses to the viewer.
Metadata callbacks must consult trusted, revision-matched records, never viewer
input, raw provider titles, or guesses based on track identifiers.
"""
from __future__ import annotations

from collections.abc import Callable, Iterator
from dataclasses import dataclass, replace
from datetime import datetime, timezone
import hmac
import re
import secrets

from .delivery_offers import DeliveryOffer, OfferRequest, OfferSelection
from .media_index import MediaIndex
from .ozma_media import AssociationKind, MediaId
from .ozma_media_links import MediaLinkRepository
from .ozma_media_representations import MediaRepresentations


@dataclass(frozen=True)
class TrackMetadata:
    language: str | None = None
    audio_description: bool = False
    commentary: bool = False
    hearing_impaired: bool = False
    forced: bool = False


@dataclass(frozen=True, repr=False)
class MediaChoiceSelection:
    """Host-only result, including the exact offer and grant. Reauthorize at delivery."""
    edition: MediaId | None
    representation: MediaId
    selection: OfferSelection
    audio_track_id: str | None
    subtitle_track_id: str | None


_LANGUAGES = {
    'en': 'English', 'eng': 'English', 'es': 'Spanish', 'spa': 'Spanish',
    'fr': 'French', 'fra': 'French', 'fre': 'French', 'de': 'German',
    'deu': 'German', 'ger': 'German', 'ja': 'Japanese', 'jpn': 'Japanese',
    'it': 'Italian', 'ita': 'Italian', 'zh': 'Chinese', 'zho': 'Chinese',
    'pt': 'Portuguese', 'por': 'Portuguese', 'ko': 'Korean', 'kor': 'Korean',
}


def _label(value: str | None, fallback: str) -> str:
    if value and re.fullmatch(r"[^\W\d_][\w '’(),-]{0,63}", value):
        return value
    return fallback


def _track_label(kind: str, number: int, metadata: TrackMetadata | None) -> str:
    parts = [f'{kind.capitalize()} {number}']
    if metadata:
        language = metadata.language or ''
        if language.lower() not in ('', 'und'):
            name = _LANGUAGES.get(language.lower(), _label(language, ''))
            if name:
                parts.append(name)
        if kind == 'audio' and metadata.audio_description is True:
            parts.append('Audio description')
        if kind == 'subtitle' and metadata.hearing_impaired is True:
            parts.append('SDH')
        if kind == 'subtitle' and metadata.forced is True:
            parts.append('Forced')
        if metadata.commentary is True:
            parts.append('Commentary')
    return ' · '.join(parts)


class MediaChoices:
    def __init__(self, index: MediaIndex, links: MediaLinkRepository, *,
                 track_metadata: Callable[[DeliveryOffer, str, str], TrackMetadata | None] | None = None,
                 edition_label: Callable[[str, MediaId], str | None] | None = None):
        self._index = index
        self._links = links
        self._catalogue = MediaRepresentations(index, links)
        self._metadata = track_metadata
        self._edition_label = edition_label
        self._key = secrets.token_bytes(32)

    def _id(self, *values) -> str:
        # Instance-local handles; recompute from current immutable records on submit.
        return hmac.digest(self._key, repr(values).encode(), 'sha256').hex()

    def _tracks(self, offer: DeliveryOffer, kind: str, ids: tuple[str, ...]):
        for number, track in enumerate(dict.fromkeys(ids), 1):
            metadata = self._metadata(offer, kind, track) if self._metadata else None
            yield track, _track_label(kind, number, metadata)

    def _paths(self, scope: str, subject: MediaId, request: OfferRequest,
               at: datetime) -> Iterator[tuple[dict, dict, MediaChoiceSelection, dict, dict]]:
        if scope != request.principal_scope:
            return
        offers = self._index.list_delivery_offers_for_work(scope, request.work_id, limit=1000)
        # Link IDs distinguish revoked and subsequently re-reviewed paths. Collapse
        # corroborating provenance into a single choice for each target.
        editions = {None: None}
        for link in self._links.links(scope, subject):
            if link.association.kind == AssociationKind.EDITION:
                editions.setdefault(link.association.target, link.link_id)
        groups = {}
        for edition, edition_link in editions.items():
            targets = {}
            for link in self._links.links(scope, edition or subject):
                if link.association.kind == AssociationKind.REPRESENTATION:
                    targets.setdefault(link.association.target, link.link_id)
            for target, link_id in targets.items():
                row = self._index.get_catalog_item(scope, target.source, target.id)
                if not row:
                    continue
                identity = (target.source, target.id, row['source_revision'])
                for offer in offers:
                    if (offer.provider, offer.provider_item_id, offer.source_revision) != identity:
                        continue
                    if request.edition_id is not None and request.edition_id != offer.edition_id:
                        continue
                    exact = replace(request, edition_id=offer.edition_id)
                    if not self._catalogue.select(scope, subject, target, exact, edition=edition,
                                                  rendition_id=offer.rendition_id, at=at):
                        continue
                    selection = self._index.select_delivery_offer(
                        exact, representation=identity,
                        rendition_id=offer.rendition_id, at=at)
                    if not selection or selection.offer != offer:
                        continue
                    key = (edition, offer.edition_id)
                    if key not in groups:
                        title = self._edition_label(scope, edition) if edition and self._edition_label else None
                        label = _label(title, f'Edition {len(groups) + 1}')
                        groups[key] = {
                            'id': self._id(scope, subject, request, key, edition_link, label),
                            'label': label, 'representations': [],
                        }
                    group = groups[key]
                    audio = tuple(self._tracks(offer, 'audio', offer.audio_track_ids))
                    subtitles = tuple(self._tracks(offer, 'subtitle', offer.subtitle_track_ids))
                    number = len(group['representations']) + 1
                    label = f'Version {number} · {offer.width} × {offer.height}'
                    rid = self._id(group['id'], target, link_id, selection, audio, subtitles, label)
                    rep = {'id': rid, 'label': label}
                    mappings = []
                    for name, tracks in [('audio', audio), ('subtitles', subtitles)]:
                        mapping = {}
                        rep[name] = []
                        for track, text in tracks:
                            token = self._id(rid, name, track)
                            mapping[token] = track
                            rep[name].append({'id': token, 'label': text})
                        mappings.append(mapping)
                    group['representations'].append(rep)
                    result = MediaChoiceSelection(edition, target, selection, None, None)
                    yield group, rep, result, *mappings

    def project(self, scope: str, subject: MediaId, request: OfferRequest, *,
                at: datetime | None = None) -> dict:
        groups = {}
        for group, *_ in self._paths(scope, subject, request, at or datetime.now(timezone.utc)):
            groups[group['id']] = group
        return {'editions': list(groups.values())}

    def submit(self, scope: str, subject: MediaId, request: OfferRequest, payload: object, *,
               at: datetime | None = None) -> MediaChoiceSelection | None:
        """Require all four IDs. Null means subtitles off or no enumerated audio."""
        fields = {'edition_id', 'representation_id', 'audio_id', 'subtitle_id'}
        if not isinstance(payload, dict) or payload.keys() != fields:
            return None
        if any(value is not None and type(value) is not str for value in payload.values()):
            return None
        audio_id, subtitle_id = payload['audio_id'], payload['subtitle_id']
        now = at or datetime.now(timezone.utc)
        for group, rep, result, audio, subtitles in self._paths(scope, subject, request, now):
            if group['id'] != payload['edition_id'] or rep['id'] != payload['representation_id']:
                continue
            if audio_id not in audio and (audio or audio_id is not None):
                return None
            if subtitle_id is not None and subtitle_id not in subtitles:
                return None
            return replace(result, audio_track_id=audio.get(audio_id),
                           subtitle_track_id=subtitles.get(subtitle_id))
        return None
