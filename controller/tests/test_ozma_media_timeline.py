from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import tempfile
import unittest

from controller.media_index import MediaIndex, ProviderMediaItem
from controller.media_presentation import catalogue_chapters
from controller.ozma_media import AssociationKind, MediaAssociation, MediaId
from controller.ozma_media_links import CatalogueConflict, MediaLinkRepository, TimelineCue


SOURCE = MediaId('library', 'movie', '1')
ORIGIN = MediaId('guide', 'series', '1')
CHAPTER = MediaId('extras', 'video', '1')
SUBTITLE = MediaId('captions', 'subtitle', '1')
AUDIO = MediaId('tracks', 'audio', '1')


class TimelineTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / 'links.db'
        self.index = MediaIndex(Path(tmp.name) / 'catalog.db')
        self.repo = MediaLinkRepository(self.path, self.index,
                                        can_edit=lambda scope, key: scope in ('alice', 'bob'))
        self.revs = {key: 'v1' for key in (SOURCE, ORIGIN, CHAPTER, SUBTITLE, AUDIO)}
        for key in self.revs:
            self.sync(key, 'v1')
        self.link_id = self.link(AssociationKind.RELATED, CHAPTER)

    def sync(self, key, revision, scope='alice'):
        rows = [ProviderMediaItem(key.source, key.id, scope, 'Private title', key.kind,
                                  revision, {})] if revision else []
        self.index.sync(key.source, scope, rows, cursor='c', completed=True, full_scan=True)

    def link(self, kind, target):
        return self.repo.add('alice', SOURCE, MediaAssociation(kind, ORIGIN, target),
                             expected_revisions=self.revs).link_id

    def chapter(self, start=0, end=10):
        return self.repo.add_cue('alice', SOURCE, self.link_id, start_ms=start, end_ms=end,
                                 kind='chapter')

    def test_durable_overlaps_and_half_open_boundaries(self):
        sub = self.link(AssociationKind.SUBTITLE, SUBTITLE)
        audio = self.link(AssociationKind.AUDIO, AUDIO)
        later = self.chapter(10, 20)
        track = self.repo.add_cue('alice', SOURCE, audio, start_ms=5, end_ms=15, kind='audio')
        text = self.repo.add_cue('alice', SOURCE, sub, start_ms=5, end_ms=15, kind='subtitle')
        short = self.chapter(5, 9)
        first = self.chapter()
        self.assertEqual(first, TimelineCue('chapter', 0, 10, self.link_id, CHAPTER))
        self.assertEqual(text.target, SUBTITLE)
        self.assertEqual(track.target, AUDIO)
        reader = MediaLinkRepository(self.path, self.index)
        for pos, expected in [(None, (first, short, text, track, later)), (0, (first,)),
                              (5, (first, short, text, track)), (10, (text, track, later)),
                              (15, (later,)), (20, ())]:
            self.assertEqual(reader.timeline('alice', SOURCE, position_ms=pos), expected)

    def test_chapter_projection_uses_exact_timeline_and_current_scope(self):
        self.chapter(200,1800)
        self.chapter(1800,3500)
        audio = self.link(AssociationKind.AUDIO,AUDIO)
        self.repo.add_cue('alice',SOURCE,audio,start_ms=0,end_ms=1500,kind='audio')
        project = catalogue_chapters(self.index,self.repo,'alice')
        self.assertEqual(project(SOURCE,2),[dict(start_ms=200,end_ms=1800,title='Private title')])
        self.assertEqual(project(ORIGIN,5),[])
        self.assertEqual(catalogue_chapters(self.index,self.repo,'bob')(SOURCE,5),[])
        self.sync(CHAPTER,'v2')
        self.assertEqual(project(SOURCE,5),[])

    def test_scope_source_and_edit_policy(self):
        cue = self.chapter()
        for key in self.revs:
            self.sync(key, 'v1', 'bob')
        for scope, source in [('bob', SOURCE), ('alice', ORIGIN)]:
            self.assertEqual(self.repo.timeline(scope, source), ())
            with self.assertRaises(CatalogueConflict):
                self.repo.add_cue(scope, source, self.link_id, start_ms=0, end_ms=10, kind='chapter')
            self.assertFalse(self.repo.revoke_cue(scope, source, self.link_id, start_ms=0, end_ms=10))
        reader = MediaLinkRepository(self.path, self.index)
        with self.assertRaises(PermissionError):
            reader.add_cue('alice', SOURCE, self.link_id, start_ms=0, end_ms=10, kind='chapter')
        with self.assertRaises(PermissionError):
            reader.revoke_cue('alice', SOURCE, self.link_id, start_ms=0, end_ms=10)
        with self.assertRaises(ValueError):
            reader.timeline(' ', SOURCE)
        self.assertEqual(reader.timeline('alice', SOURCE), (cue,))

    def test_missing_and_revised_endpoints_require_review_and_new_cues(self):
        for key in (SOURCE, ORIGIN, CHAPTER):
            self.chapter()
            for revision in (None, 'v2'):
                self.sync(key, revision)
                self.assertEqual(self.repo.timeline('alice', SOURCE), ())
                with self.assertRaises(CatalogueConflict):
                    self.chapter()
            self.revs[key] = 'v2'
            replacement = self.link(AssociationKind.RELATED, CHAPTER)
            with self.assertRaises(CatalogueConflict):
                self.chapter()
            self.assertEqual(self.repo.timeline('alice', SOURCE), ())
            self.link_id = replacement

    def test_validation_and_no_custom_labels(self):
        for bad in (-1, True, 1.0, '1', 2**63):
            with self.assertRaises(ValueError):
                self.chapter(bad, 10)
            with self.assertRaises(ValueError):
                self.chapter(0, bad)
            with self.assertRaises(ValueError):
                self.repo.timeline('alice', SOURCE, bad)
        for end in (0, 1):
            with self.assertRaises(ValueError):
                self.chapter(1, end)
        for kind in ('audio', 'subtitle', 'Private title', None):
            with self.assertRaises(ValueError):
                self.repo.add_cue('alice', SOURCE, self.link_id, start_ms=0, end_ms=1, kind=kind)
        with self.assertRaises(TypeError):
            self.repo.add_cue('alice', SOURCE, self.link_id, start_ms=0, end_ms=1,
                              kind='chapter', label='Private title')
        self.assertEqual(self.repo.timeline('alice', SOURCE), ())

    def test_concurrent_duplicates_interval_removal_and_link_revocation(self):
        with ThreadPoolExecutor(max_workers=4) as pool:
            cues = list(pool.map(self.chapter, [0, 1, 2] * 4))
            self.assertEqual(self.repo.timeline('alice', SOURCE), tuple(cues[:3]))
            removed = pool.map(lambda _: self.repo.revoke_cue(
                'alice', SOURCE, self.link_id, start_ms=1, end_ms=10), range(4))
            self.assertEqual(sum(removed), 1)
        self.assertEqual(self.repo.timeline('alice', SOURCE), (cues[0], cues[2]))
        self.assertTrue(self.repo.revoke('alice', SOURCE, self.link_id))
        self.assertEqual(self.repo.timeline('alice', SOURCE), ())
        with self.assertRaises(CatalogueConflict):
            self.chapter()
