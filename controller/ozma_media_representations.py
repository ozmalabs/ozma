"""Viewer-local, explicit catalogue choices. Compatibility does not authorize playback."""
from dataclasses import replace
from datetime import datetime

from .delivery_offers import OfferRequest
from .media_index import MediaIndex
from .ozma_media import AssociationKind, MediaAssociation, MediaId
from .ozma_media_links import MediaLinkRepository


class MediaRepresentations:
    """Use the same index as the link repository and a host-authenticated scope."""

    def __init__(self, index: MediaIndex, links: MediaLinkRepository):
        self._index = index
        self._links = links

    def editions(self, scope: str, subject: MediaId) -> tuple[MediaAssociation, ...]:
        return tuple(a for a in self._links.associations(scope, subject)
                     if a.kind == AssociationKind.EDITION)

    def representations(self, scope: str, subject: MediaId, *,
                        edition: MediaId | None = None) -> tuple[MediaAssociation, ...]:
        """Without an edition, show only direct links. Preserve distinct provenance."""
        if edition is not None and not any(a.target == edition for a in self.editions(scope, subject)):
            return ()
        return tuple(a for a in self._links.associations(scope, edition or subject)
                     if a.kind == AssociationKind.REPRESENTATION)

    def select(self, scope: str, subject: MediaId, representation: MediaId, request: OfferRequest,
               *, edition: MediaId | None = None, rendition_id: str | None = None,
               at: datetime | None = None) -> MediaAssociation | None:
        """Check one explicit path, optionally narrowing a multi-source item to one stream.

        Return only the first matching catalogue association. Recheck on each call;
        never turn an association or a prior selection into delivery authority.
        """
        if request.principal_scope != scope:
            return None
        choices = self.representations(scope, subject, edition=edition)
        choice = next((a for a in choices if a.target == representation), None)
        if choice is None:
            return None

        rows = {}
        for key in dict.fromkeys((subject, edition or representation, representation)):
            row = self._index.get_catalog_item(scope, key.source, key.id)
            if not row or row['media_type'] != key.kind:
                return None
            identity = row['media_identity']
            if identity and identity['work_id'] != request.work_id:
                return None
            rows[key] = row
        # Use canonical provider edition IDs when available. Otherwise an
        # explicit edition must itself identify the delivery edition.
        identity = rows[edition or representation]['media_identity']
        edition_id = identity['edition_id'] if identity else edition.id if edition else None
        if edition_id is not None:
            if request.edition_id is not None and request.edition_id != edition_id:
                return None
            request = replace(request, edition_id=edition_id)

        selected = self._index.select_delivery_offer(
            request, at=at, rendition_id=rendition_id,
            representation=(representation.source,representation.id,rows[representation]['source_revision']),
        )
        return choice if selected else None
