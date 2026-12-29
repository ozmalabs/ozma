from dataclasses import replace
from datetime import datetime, timedelta, timezone
from pathlib import Path
import tempfile
import unittest

from controller.delivery_offers import (
    DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness, OfferRequest,
)
from controller.media_index import MediaIndex, ProviderMediaItem
from controller.ozma_media import AssociationKind, MediaAssociation, MediaId
from controller.ozma_media_links import MediaLinkRepository
from controller.ozma_media_representations import MediaRepresentations


WORK = MediaId('guide', 'movie', 'work')
CUT = MediaId('cuts', 'movie', 'theatrical')
OTHER = MediaId('cuts2', 'movie', 'extended')
HD = MediaId('hd', 'movie', 'file')
UHD = MediaId('uhd', 'movie', 'file')
ORIGIN = MediaId('review', 'movie', 'record')
REVISIONS = {key: 'v1' for key in (WORK, CUT, OTHER, HD, UHD, ORIGIN)}
NOW = datetime(2026, 1, 1, tzinfo=timezone.utc)
REQUEST = OfferRequest('movie:tmdb:7', 'alice')


class RepresentationsTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.index = MediaIndex(Path(tmp.name) / 'catalog.db')
        self.links = MediaLinkRepository(Path(tmp.name) / 'links.db', self.index,
                                        can_edit=lambda scope, key: scope == 'alice')
        self.view = MediaRepresentations(self.index, self.links)
        for key in REVISIONS:
            self.sync(key)
        self.cut = self.link(WORK, CUT, AssociationKind.EDITION)
        self.hd = self.link(CUT, HD)

    def sync(self, key, scope='alice', revision='v1'):
        item = ProviderMediaItem(key.source, key.id, scope, 'Same title', key.kind, revision,
                                 {'Path': 'https://private.invalid'}, provider_ids={'Tmdb': '7'})
        self.index.sync(key.source, scope, [item], cursor='c', completed=True, full_scan=True)

    def link(self, source, target, kind=AssociationKind.REPRESENTATION, provenance=ORIGIN):
        return self.links.add('alice', source, MediaAssociation(kind, provenance, target),
                              expected_revisions=REVISIONS)

    def offer(self, key=HD, width=1920, revision='v1', edition_id='cuts:theatrical'):
        evidence = OfferEvidence(OfferEvidenceKind.provider_playback_info, revision, NOW,
                                 'https://private.invalid/token')
        offer = DeliveryOffer('private-' + key.source, REQUEST.work_id, edition_id, 'original',
                              key.source, key.id, 'alice', revision, OfferReadiness.ready, NOW,
                              width, 1080, 'h264', ('en',), ('cc',), evidence)
        self.index.put_delivery_offer(offer)
        self.index.put_offer_grant(OfferGrant('grant-' + key.source, offer.offer_id, 'alice',
                                              frozenset({'playback.read'})))
        return offer

    def select(self, request=REQUEST, edition=CUT, at=NOW, **kwargs):
        return self.view.select('alice', WORK, HD, request, edition=edition, at=at, **kwargs)

    def test_order_provenance_and_explicit_paths(self):
        self.assertEqual(self.view.representations('alice', WORK), ())
        self.assertEqual(self.view.editions('alice', WORK), (self.cut.association,))
        other = self.link(WORK, OTHER, AssociationKind.EDITION)
        uhd = self.link(CUT, UHD)
        corroboration = self.link(CUT, HD, provenance=CUT)
        self.link(CUT, WORK, AssociationKind.RELATED)
        self.assertEqual(self.view.editions('alice', WORK), (self.cut.association, other.association))
        self.assertEqual(self.view.representations('alice', WORK, edition=CUT),
                         (self.hd.association, uhd.association, corroboration.association))
        self.assertEqual(self.view.representations('alice', WORK, edition=OTHER), ())
        direct = self.link(WORK, HD)
        self.assertEqual(self.view.representations('alice', WORK), (direct.association,))
        self.offer(edition_id='hd:file')
        self.assertEqual(self.select(edition=None), direct.association)
        self.assertIsNone(self.select())

    def test_viewer_scope(self):
        for key in REVISIONS:
            self.sync(key, 'bob')
        self.offer()
        self.assertEqual(self.view.editions('bob', WORK), ())
        self.assertEqual(self.view.representations('bob', WORK, edition=CUT), ())
        self.assertIsNone(self.select(replace(REQUEST, principal_scope='bob')))
        self.assertIsNone(self.view.select('bob', WORK, HD, REQUEST, edition=CUT, at=NOW))

    def test_changed_review_or_missing_item_invalidates_path(self):
        self.offer()
        for key in (WORK, CUT, HD, ORIGIN):
            with self.subTest(key=key):
                self.sync(key, revision='v2')
                self.assertIsNone(self.select())
                self.sync(key)
                self.assertEqual(self.select(), self.hd.association)
        self.index.sync(HD.source, 'alice', [], cursor='c', completed=True, full_scan=True)
        self.assertIsNone(self.select())

    def test_revocation_at_either_hop(self):
        self.offer()
        self.links.revoke('alice', CUT, self.hd.link_id)
        self.assertIsNone(self.select())
        self.link(CUT, HD)
        self.assertEqual(self.select(), self.hd.association)
        self.links.revoke('alice', WORK, self.cut.link_id)
        self.assertIsNone(self.select())

    def test_exact_offer_compatibility_and_grant_revocation(self):
        self.link(CUT, UHD)
        sibling = self.offer(UHD, width=3840)
        self.assertIsNone(self.select())
        self.offer()
        self.assertEqual(self.index.select_delivery_offer(REQUEST, at=NOW).offer, sibling)
        self.assertEqual(self.select(rendition_id='original'), self.hd.association)
        self.assertIsNone(self.select(rendition_id='other'))
        self.assertIsNone(self.select(edition=None))
        self.assertIsNone(self.select(at=NOW + timedelta(minutes=6)))
        for constraint in (dict(minimum_resolution=(3840, 1080)), dict(edition_id='cuts2:extended'),
                           dict(required_audio_track_ids=frozenset({'fr'})), dict(work_id='other'),
                           dict(required_subtitle_track_ids=frozenset({'missing'}))):
            with self.subTest(constraint=constraint):
                self.assertIsNone(self.select(replace(REQUEST, **constraint)))
        self.index.revoke_offer_grant('alice', 'grant-hd', at=NOW)
        self.assertIsNone(self.select())
        self.assertEqual(self.view.representations('alice', WORK, edition=CUT)[0], self.hd.association)

    def test_old_offer_revision(self):
        self.offer(revision='old')
        self.assertIsNone(self.select())
