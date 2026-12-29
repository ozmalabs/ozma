from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import tempfile
import unittest

from controller.media_index import MediaIndex, ProviderMediaItem
from controller.ozma_media import AssociationKind, MediaAssociation, MediaId, OzmaMedia
from controller.ozma_media_links import ArtworkRole, CatalogueConflict, MediaLinkRepository


SOURCE = MediaId('library', 'movie', '1')
TARGET = MediaId('local', 'image', '1')
ORIGIN = MediaId('guide', 'series', '1')
ART = MediaAssociation(AssociationKind.ARTWORK, ORIGIN, TARGET)
REVS = {SOURCE: 's1', TARGET: 't1', ORIGIN: 'o1'}


class MediaLinksTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / 'links.db'
        self.index = MediaIndex(Path(tmp.name) / 'catalog.db')
        self.repo = MediaLinkRepository(self.path, self.index,
                                        can_edit=lambda scope, key: scope == 'alice' and key == SOURCE)
        for key, revision in REVS.items():
            self.sync(key, revision)

    def sync(self, key, revision, scope='alice'):
        rows = [ProviderMediaItem(key.source, key.id, scope, 'Item', key.kind, revision, {})] if revision else []
        self.index.sync(key.source, scope, rows, cursor='c', completed=True, full_scan=True)

    def add(self, role='poster', revisions=REVS):
        return self.repo.add('alice', SOURCE, ART, role=role, expected_revisions=revisions)

    def test_durable_projection_roles_and_order(self):
        first = self.add()
        self.assertEqual(self.add(), first)
        related = MediaAssociation(AssociationKind.RELATED, SOURCE, ORIGIN)
        second = self.repo.add('alice', SOURCE, related, expected_revisions=REVS)
        third = self.add('cover')
        reader = MediaLinkRepository(self.path, self.index)
        self.assertEqual(reader.links('alice', SOURCE), (first, second, third))
        self.assertEqual(reader.artwork('alice', SOURCE, ArtworkRole.COVER), (TARGET,))
        self.assertEqual(reader.artwork('alice', SOURCE, 'thumbnail'), ())
        associations = reader.associations('alice', SOURCE)
        self.assertEqual(associations, (ART, related))
        view = OzmaMedia.from_index(self.index, 'alice', SOURCE, associations=associations)
        self.assertEqual([a['kind'] for a in view['associations']], ['artwork', 'related'])
        self.assertTrue(self.repo.revoke('alice', SOURCE, first.link_id))
        self.assertEqual(reader.artwork('alice', SOURCE, 'poster'), ())
        self.assertEqual(reader.associations('alice', SOURCE), (related, ART))

    def test_scopes_and_host_policy(self):
        link = self.add()
        for key, revision in REVS.items():
            self.sync(key, revision, 'bob')
        self.assertEqual(self.repo.links('bob', SOURCE), ())
        for repo, scope in [(self.repo, 'bob'), (MediaLinkRepository(self.path, self.index), 'alice')]:
            with self.assertRaises(PermissionError):
                repo.add(scope, SOURCE, ART, role='cover', expected_revisions=REVS)
            with self.assertRaises(PermissionError):
                repo.revoke(scope, SOURCE, link.link_id)
        with self.assertRaises(ValueError):
            self.repo.links(' ', SOURCE)
        with self.assertRaises(ValueError):
            MediaLinkRepository(self.index.path, self.index)
        self.assertEqual(self.repo.links('alice', SOURCE), (link,))

    def test_each_endpoint_must_remain_fresh_and_reviewed(self):
        revisions = REVS.copy()
        link = self.add()
        for key in REVS:
            with self.subTest(key=key):
                self.sync(key, None)
                self.assertEqual(self.repo.links('alice', SOURCE), ())
                with self.assertRaises(CatalogueConflict):
                    self.add(revisions=revisions)
                self.sync(key, 'changed')
                self.assertEqual(self.repo.artwork('alice', SOURCE, 'poster'), ())
                with self.assertRaises(CatalogueConflict):
                    self.add(revisions=revisions)
                revisions[key] = 'changed'
                replacement = self.add(revisions=revisions)
                self.assertFalse(self.repo.revoke('alice', SOURCE, link.link_id))
                self.assertEqual(self.repo.links('alice', SOURCE), (replacement,))
                link = replacement

    def test_validation(self):
        for role in (None, 'banner'):
            with self.assertRaises(ValueError):
                self.add(role)
        with self.assertRaises(ValueError):
            self.repo.add('alice', SOURCE, MediaAssociation(AssociationKind.RELATED, SOURCE, TARGET),
                          role='poster', expected_revisions=REVS)
        with self.assertRaises(CatalogueConflict):
            self.add(revisions={SOURCE: 's1', TARGET: 't1'})
        wrong = MediaId('local', 'movie', '1')
        with self.assertRaises(CatalogueConflict):
            self.repo.add('alice', SOURCE, MediaAssociation(AssociationKind.RELATED, SOURCE, wrong),
                          expected_revisions={SOURCE: 's1', wrong: 't1'})

    def test_concurrent_duplicate_and_distinct_edits(self):
        with ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(self.add, list(ArtworkRole) * 3))
            self.assertEqual(len(set(results)), 4)
            self.assertEqual(set(self.repo.links('alice', SOURCE)), set(results))
            removed = list(pool.map(lambda link: self.repo.revoke('alice', SOURCE, link.link_id), results))
        self.assertEqual(sum(removed), 4)
        self.assertEqual(self.repo.links('alice', SOURCE), ())
