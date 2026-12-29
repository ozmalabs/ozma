"""Offline SQLite catalogue, reviewed links and scoped grants."""
from dataclasses import replace
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import tempfile
import unittest

from controller.delivery_offers import (
    DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness, OfferRequest,
)
from controller.media_choices import MediaChoices, TrackMetadata
from controller.media_index import MediaIndex, ProviderMediaItem
from controller.ozma_media import AssociationKind, MediaAssociation, MediaId
from controller.ozma_media_links import MediaLinkRepository


NOW = datetime(2026, 1, 1, tzinfo=timezone.utc)
WORK, CUT, EXTENDED, HD, UHD, ALT, REVIEW = (
    MediaId('private-' + name, 'movie', 'private-item')
    for name in ('work', 'cut', 'extended', 'hd', 'uhd', 'alt', 'review')
)
REQUEST = OfferRequest('movie:tmdb:7', 'alice')


def offline_fixture(directory):
    index = MediaIndex(Path(directory) / 'catalog.db')
    links = MediaLinkRepository(Path(directory) / 'links.db', index,
                                can_edit=lambda scope, key: scope == 'alice')
    revisions = dict.fromkeys((WORK, CUT, EXTENDED, HD, UHD, ALT, REVIEW), 'v1')
    for key in revisions:
        item = ProviderMediaItem(key.source, key.id, 'alice', 'https://private.invalid',
                                 key.kind, 'v1', {'Path': 'private'}, provider_ids={'Tmdb': '7'})
        index.sync(key.source, 'alice', [item], cursor='c', completed=True, full_scan=True)
    evidence = OfferEvidence(OfferEvidenceKind.provider_playback_info, 'v1', NOW,
                             'https://private.invalid/token')
    for edition, versions in [(CUT, [HD, UHD]), (EXTENDED, [ALT])]:
        links.add('alice', WORK, MediaAssociation(AssociationKind.EDITION, REVIEW, edition),
                  expected_revisions=revisions)
        for target in versions:
            links.add('alice', edition, MediaAssociation(AssociationKind.REPRESENTATION, REVIEW, target),
                      expected_revisions=revisions)
            width, height = (3840, 2160) if target == UHD else (1920, 1080)
            offer = DeliveryOffer(
                'offer-' + target.source, REQUEST.work_id, f'{edition.source}:{edition.id}',
                'private-rendition', target.source, target.id, 'alice', 'v1', OfferReadiness.ready,
                NOW, width, height, 'private-codec', ('private-a', 'private-b', 'en-commentary'),
                ('private-a', 'private-s'), evidence)
            index.put_delivery_offer(offer)
            index.put_offer_grant(OfferGrant('grant-' + target.source, offer.offer_id, 'alice',
                                             frozenset({'playback.read'})))
    metadata = {
        ('audio', 'private-a'): TrackMetadata('eng', audio_description=True),
        ('audio', 'private-b'): TrackMetadata('fr', commentary=True),
        ('subtitle', 'private-a'): TrackMetadata('es', hearing_impaired=True),
        ('subtitle', 'private-s'): TrackMetadata('en', forced=True),
    }
    choices = MediaChoices(index, links,
                           edition_label=lambda scope, key: 'Theatrical' if key == CUT else 'Extended',
                           track_metadata=lambda offer, kind, track: metadata.get((kind, track)))
    return choices, index, links, metadata


class MediaChoicesTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.choices, self.index, self.links, self.metadata = offline_fixture(directory.name)
        self.view = self.choices.project('alice', WORK, REQUEST, at=NOW)
        self.first, self.second = self.view['editions']
        self.hd, self.uhd = self.first['representations']
        self.payload = dict(edition_id=self.first['id'], representation_id=self.hd['id'],
                            audio_id=self.hd['audio'][1]['id'], subtitle_id=self.hd['subtitles'][0]['id'])

    def submit(self, **changes):
        return self.choices.submit('alice', WORK, REQUEST, self.payload | changes, at=NOW)

    def test_safe_projection_and_exact_selection(self):
        self.assertEqual([self.first['label'], self.second['label']], ['Theatrical', 'Extended'])
        self.assertEqual(len(self.second['representations']), 1)
        self.assertNotRegex(json.dumps(self.view), 'private|https|alice|tmdb|offer|grant|en-commentary')
        self.assertEqual([t['label'] for t in self.hd['audio']], [
            'Audio 1 · English · Audio description', 'Audio 2 · French · Commentary', 'Audio 3'])
        self.assertEqual([t['label'] for t in self.hd['subtitles']], [
            'Subtitle 1 · Spanish · SDH', 'Subtitle 2 · English · Forced'])
        result = self.submit()
        self.assertEqual((result.edition, result.representation), (CUT, HD))
        self.assertEqual(result.selection.offer.provider, HD.source)
        self.assertEqual((result.audio_track_id, result.subtitle_track_id), ('private-b', 'private-a'))
        self.assertIsNone(self.submit(subtitle_id=None).subtitle_track_id)

    def test_scope_and_explicit_path(self):
        self.assertEqual(self.choices.project('bob', WORK, REQUEST, at=NOW), {'editions': []})
        self.assertIsNone(self.choices.submit('bob', WORK, REQUEST, self.payload, at=NOW))
        for change in [dict(edition_id=self.second['id']), dict(audio_id=None),
                       dict(audio_id=self.uhd['audio'][0]['id']), dict(subtitle_id='private-a'),
                       dict(audio_id=self.hd['subtitles'][0]['id']), dict(audio_id=[]),
                       dict(grant_id='grant-private-hd')]:
            with self.subTest(change=change):
                self.assertIsNone(self.submit(**change))
        del self.payload['subtitle_id']
        self.assertIsNone(self.submit())

    def test_freshness_and_revocation(self):
        later = NOW + timedelta(minutes=6)
        self.assertIsNone(self.choices.submit('alice', WORK, REQUEST, self.payload, at=later))
        self.index.revoke_offer_grant('alice', 'grant-' + HD.source, at=NOW)
        self.assertIsNone(self.submit())
        current = self.choices.project('alice', WORK, REQUEST, at=NOW)
        self.assertEqual(len(current['editions'][0]['representations']), 1)

    def test_changed_trusted_labels_and_catalogue(self):
        old = self.metadata.pop(('audio', 'private-b'))
        self.assertIsNone(self.submit())
        self.metadata['audio', 'private-b'] = old
        link = self.links.links('alice', CUT)[0]
        self.links.revoke('alice', CUT, link.link_id)
        self.assertIsNone(self.submit())

    def test_compatibility(self):
        request = replace(REQUEST, minimum_resolution=(3840, 2160))
        self.assertIsNone(self.choices.submit('alice', WORK, request, self.payload, at=NOW))
        editions = self.choices.project('alice', WORK, request, at=NOW)['editions']
        self.assertEqual(len(editions), 1)
        self.assertEqual(len(editions[0]['representations']), 1)
        request = replace(REQUEST, required_audio_track_ids=frozenset({'missing'}))
        self.assertEqual(self.choices.project('alice', WORK, request, at=NOW), {'editions': []})

    def test_old_revision_cannot_share_current_rendition(self):
        current = self.submit().selection.offer
        stale = replace(current, offer_id='old', source_revision='v0',
                        verified_readiness_evidence=replace(current.verified_readiness_evidence,
                                                            source_revision='v0'))
        self.index.put_delivery_offer(stale)
        self.index.put_offer_grant(OfferGrant('old-grant', 'old', 'alice', frozenset({'playback.read'})))
        self.assertEqual(self.choices.project('alice', WORK, REQUEST, at=NOW), self.view)
