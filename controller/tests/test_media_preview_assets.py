from io import BytesIO
import unittest
from unittest.mock import Mock

from PIL import Image

from controller.media_index import ProviderMediaItem
from controller.media_preview_assets import MediaPreviewAssets, review_fixture


class PreviewAssetsTest(unittest.TestCase):
    def setUp(self):
        assets, self.viewer, self.subject = self.enterContext(review_fixture())
        self.repo = assets._repo
        self.index = assets._index
        self.authorize = Mock(wraps=assets._authorize)
        self.read = Mock(wraps=assets._read)
        self.now = 0
        self.assets = MediaPreviewAssets(self.index, self.repo, authorize=self.authorize,
                                         read_asset=self.read, clock=lambda: self.now,
                                         ttl_seconds=10)
        self.cue = self.repo.timeline(self.viewer, self.subject)[0]
        self.art = self.repo.links(self.viewer, self.cue.target)[0]

    def prepare(self, duration=20):
        return self.assets.prepare(self.viewer, self.subject, duration)

    def resolve(self, token):
        return self.assets.resolve(self.viewer, self.subject, token)

    def feature(self, **kwargs):
        return self.assets.prepare_feature(self.viewer, self.subject, **kwargs)

    def test_feature_scope_grant_and_shared_limits(self):
        self.assets.PER_VIEWER = 1
        chapter = self.prepare()[0]['asset']
        token = self.feature()['asset']
        self.assertIsNone(self.resolve(chapter))
        self.assertIsNone(self.assets.resolve('other', self.subject, token))
        self.assertIsNone(self.assets.resolve(self.viewer, self.cue.target, token))
        self.assertTrue(self.resolve(token))
        self.assertIsNone(self.authorize.call_args.args[2])
        self.authorize.return_value = False
        self.assertIsNone(self.resolve(token))
        self.authorize.return_value = True
        self.assertIsNone(self.resolve(token))
        token = self.feature()['asset']
        self.now = 10
        self.assertIsNone(self.resolve(token))

    def test_feature_rechecks_link_and_revision(self):
        token = self.feature()['asset']
        backdrop = next(link for link in self.repo.links(self.viewer, self.subject)
                        if link.role == 'backdrop')
        self.repo.revoke(self.viewer, self.subject, backdrop.link_id)
        self.assertIsNone(self.resolve(token))
        fallback = self.feature()
        self.assertEqual(fallback['role'], 'cover')
        image = self.art.association.target
        item = ProviderMediaItem(image.source, image.id, self.viewer, 'New', 'image', 'r2', {})
        self.index.sync(image.source, self.viewer, [item], cursor='d', completed=True, full_scan=False)
        self.assertIsNone(self.resolve(fallback['asset']))
        self.assertIsNone(self.feature())

    def test_feature_fallback_and_revocation_during_load(self):
        self.authorize.side_effect = [True, False, True, True]
        self.assertEqual(self.feature()['role'], 'cover')
        self.authorize.side_effect = None
        self.read.side_effect = [b'bad', OSError()]
        self.assertIsNone(self.feature())
        self.assertIsNone(self.feature(roles=('poster', 'unknown')))

    def test_review_intervals_and_pixels(self):
        rows = self.prepare(60)
        self.assertEqual([(r['start_ms'], r['end_ms']) for r in rows],
                         [(0, 20000), (20000, 40000), (40000, 60000)])
        for row in rows:
            self.assertEqual(set(row), {'start_ms', 'end_ms', 'asset'})
            self.assertRegex(row['asset'], r'^[0-9a-f]{64}$')
            png = self.resolve(row['asset'])
            self.assertLessEqual(len(png), 256 * 1024)
            with Image.open(BytesIO(png)) as image:
                self.assertEqual(image.format, 'PNG')
                self.assertEqual(image.info, {})
                image.verify()

    def test_no_grant_by_handle_alone(self):
        token = self.prepare()[0]['asset']
        self.assertIsNone(self.assets.resolve('other', self.subject, token))
        self.assertIsNone(self.assets.resolve(self.viewer, self.cue.target, token))
        for invalid in (None, [], 'A' * 64, token + '\n', '0' * 64):
            self.assertIsNone(self.resolve(invalid))
        self.assertTrue(self.resolve(token))
        self.authorize.assert_called_with(self.viewer, self.subject, self.cue.target,
                                          self.art.association.target, 'r1')
        self.authorize.return_value = False
        self.assertIsNone(self.resolve(token))
        self.authorize.return_value = True
        self.assertIsNone(self.resolve(token))
        self.read.assert_called_once()

    def test_bad_duration_denial_and_bad_pixels(self):
        for duration in (None, True, -1, float('nan'), float('inf'), 19.99):
            self.assertEqual(self.prepare(duration), [])
        self.authorize.return_value = False
        self.assertEqual(self.prepare(), [])
        self.read.assert_not_called()
        self.authorize.return_value = True
        self.read.return_value = b'https://example.invalid'
        self.assertEqual(self.prepare(), [])

    def test_revoked_during_load(self):
        self.authorize.side_effect = [True, False]
        self.assertEqual(self.prepare(), [])

    def test_cue_revoked(self):
        token = self.prepare()[0]['asset']
        self.repo.revoke_cue(self.viewer, self.subject, self.cue.link_id,
                             start_ms=0, end_ms=20000)
        self.assertIsNone(self.resolve(token))

    def test_overlap_uses_one_image_and_preserves_later_intervals(self):
        self.repo.add_cue(self.viewer,self.subject,self.cue.link_id,start_ms=19000,end_ms=21000,kind='chapter')
        rows = self.prepare(60)
        self.assertEqual([r['start_ms'] for r in rows],[0,20000,40000])


    def test_artwork_revoked(self):
        token = self.prepare()[0]['asset']
        self.repo.revoke(self.viewer, self.cue.target, self.art.link_id)
        self.assertIsNone(self.resolve(token))

    def test_image_revision_changed(self):
        token = self.prepare()[0]['asset']
        image = self.art.association.target
        item = ProviderMediaItem(image.source, image.id, self.viewer, 'New', 'image', 'r2', {})
        self.index.sync(image.source, self.viewer, [item], cursor='d', completed=True, full_scan=False)
        self.assertIsNone(self.resolve(token))
        self.assertEqual(self.prepare(), [])

    def test_eviction_and_fixed_expiry(self):
        self.assets.PER_VIEWER = 2
        rows = self.prepare(60)
        self.assertEqual(len(rows), 2)
        self.now = 9
        token = self.prepare()[0]['asset']
        self.assertIsNone(self.resolve(rows[0]['asset']))
        self.assertTrue(self.resolve(rows[1]['asset']))
        self.now = 10
        self.assertIsNone(self.resolve(rows[1]['asset']))
        self.assertTrue(self.resolve(token))
