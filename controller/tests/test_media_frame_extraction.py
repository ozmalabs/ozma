# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
from io import BytesIO
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from PIL import Image

from controller import media_frame_extraction as frames
from controller.media_preview_assets import MediaPreviewAssets, review_fixture


def synthetic(path, transfer='bt709', duplicate=False):
    subprocess.run([
        '/usr/bin/ffmpeg', '-nostdin', '-v', 'error', '-filter_threads', '1',
        '-f', 'lavfi', '-i', 'color=red:s=960x540:r=4:d=1,'
        "drawbox=color=blue:t=fill:enable='gte(t,0.5)'", '-map', '0:v',
        *(['-map', '0:v'] if duplicate else []), '-an', '-c:v', 'ffv1', '-threads', '1',
        '-colorspace', 'bt709', '-color_primaries', 'bt709', '-color_trc', transfer, path,
    ], check=True, timeout=5, env={'LANG': 'C'})
    return path.read_bytes()


class FrameExtractionTest(unittest.TestCase):
    def setUp(self):
        self.grant = Mock(return_value=True)
        self.revision = Mock(return_value='r1')
        self.source = Mock()
        self.reader = frames.MediaFrameExtraction(authorize=self.grant,
            current_revision=self.revision, read_source=self.source)
        self.args = ('viewer', 'subject', 'chapter', 'image', 'r1')

    def read(self, data, at=0):
        self.source.return_value = data, at
        return self.reader.read_asset(*self.args)

    def test_authorization_precedes_read(self):
        for grant, revision in [(1, 'r1'), (False, 'r1'), (True, 'r2')]:
            self.grant.return_value = grant
            self.revision.return_value = revision
            self.assertIsNone(self.read(b''))
        self.source.assert_not_called()

    def test_no_locators_or_unbounded_requests(self):
        with patch.object(frames, 'run_bounded_output') as run:
            for value in ('https://invalid', 'file:/tmp/a', Path('clip'), b'#EXTM3U',
                          b'\x1aE\xdf\xa3' + bytes(frames.MAX_BYTES)):
                self.assertIsNone(self.read(value))
            for at in (-1, 0.1, False, frames.MAX_MS):
                self.assertIsNone(self.read(b'\x1aE\xdf\xa3', at))
            run.assert_not_called()

    def test_timeout_and_busy_are_misses(self):
        with patch.object(frames, 'run_bounded_output', side_effect=frames.ProbeError()) as run:
            self.assertIsNone(self.read(b'\x1aE\xdf\xa3'))
            command, timeout = run.call_args.args
            self.assertTrue(0 < timeout <= 5)
            self.assertEqual(command[command.index('-protocol_whitelist') + 1], 'file')
            self.assertIn('--cpu=3', command)
            self.assertIn('--as=1073741824', command)
            self.assertLessEqual(run.call_args.kwargs['max_output_bytes'], 2 * 1024**2)
        with frames._busy:
            self.assertIsNone(self.read(b''))
        self.source.assert_called_once_with(*self.args)


@unittest.skipUnless(all(Path('/usr/bin', tool).is_file() for tool in
                         ('ffmpeg', 'ffprobe', 'prlimit', 'nice')), 'requires Linux FFmpeg tools')
class SyntheticFrameTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.root = Path(cls.enterClassContext(TemporaryDirectory()))
        cls.path = cls.root / 'test.mkv'
        cls.clip = synthetic(cls.path)

    def setUp(self):
        self.grant = Mock(return_value=True)
        self.revision = Mock(return_value='r1')
        self.source = Mock(return_value=(self.clip, 600))
        self.reader = frames.MediaFrameExtraction(authorize=self.grant,
            current_revision=self.revision, read_source=self.source)
        self.args = ('viewer', 'subject', 'chapter', 'image', 'r1')

    def test_temporal_selection_and_clean_rgb(self):
        with self.path.open('rb', buffering=0) as fixture:
            fixture.seek(7)
            for data, at, channel in [(fixture, 499, 0), (self.clip, 500, 2)]:
                self.source.return_value = data, at
                png = self.reader.read_asset(*self.args)
                self.assertIsInstance(png, bytes)
                self.assertLessEqual(len(png), 256 * 1024)
                self.assertEqual(png[24:26], b'\x08\x02')
                with Image.open(BytesIO(png)) as image:
                    self.assertEqual((image.format, image.mode, image.size, image.info),
                                     ('PNG', 'RGB', (640, 360), {}))
                    self.assertGreater(image.getpixel((100, 100))[channel], 220)
            self.assertEqual(fixture.tell(), 7)

    def test_reject_unknown_hdr_multiple_tracks_and_end(self):
        for data, at in [(synthetic(self.root / 'pq.mkv', 'smpte2084'), 0),
                         (synthetic(self.root / 'unknown.mkv', 'unknown'), 0),
                         (synthetic(self.root / 'two.mkv', duplicate=True), 0),
                         (self.clip, 1000)]:
            self.source.return_value = data, at
            self.assertIsNone(self.reader.read_asset(*self.args))

    def test_recheck_after_transform(self):
        for callback, stale in [(self.grant, False), (self.revision, 'r2')]:
            callback.side_effect = [callback.return_value] * 3 + [stale]
            callback.reset_mock()
            self.assertIsNone(self.reader.read_asset(*self.args))
            self.assertEqual(callback.call_count, 4)
            callback.side_effect = None

    def test_preview_assets_rechecks_revision_on_resolution(self):
        fixture, scope, subject = self.enterContext(review_fixture())
        assets = MediaPreviewAssets(fixture._index, fixture._repo,
            authorize=self.reader.authorize, read_asset=self.reader.read_asset)
        row, = assets.prepare(scope, subject, 20)
        self.assertTrue(assets.resolve(scope, subject, row['asset']))
        self.revision.return_value = 'r2'
        self.assertIsNone(assets.resolve(scope, subject, row['asset']))
