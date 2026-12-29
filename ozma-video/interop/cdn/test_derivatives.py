# SPDX-License-Identifier: AGPL-3.0-only
import json
import math
import subprocess
import sys
import tempfile
import unittest
from contextlib import closing
from pathlib import Path

import origin
from derivatives import derive


def decode(body, *filters):
    return subprocess.check_output([
        'ffmpeg', '-v', 'error', '-xerror', '-threads', '1', '-i', 'pipe:0',
        *filters, '-fps_mode', 'passthrough', '-pix_fmt', 'yuv420p',
        '-threads', '1', '-f', 'rawvideo', 'pipe:1',
    ], input=body, timeout=5)


class Derivatives(unittest.TestCase):
    def test_invalid_requests(self):
        with self.assertRaises(ValueError):
            derive([b'x'] * 3, 'unknown')
        with self.assertRaises(ValueError):
            derive([], 'avc')

    def test_encoded_playback(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'archive.db'
            with closing(origin.connect(path)) as db:
                origin.initialize(db)
                subprocess.check_output([sys.executable, '-B', origin.__file__, 'record',
                                         path, '2', '1', '1000000'], timeout=15)
                parts = [db.execute('SELECT body FROM objects WHERE path=?',
                                    ('/1/' + name,)).fetchone()[0]
                         for name in ('init.mp4', 'part1.m4s', 'part2.m4s')]
        source = b''.join(parts)
        reference = decode(source, '-vf', 'scale=160:90:flags=area')
        frame_size = 160 * 90 * 3 // 2
        self.assertEqual(len(reference), 50 * frame_size)
        report = {'source_bytes': len(source), 'raw_bytes': len(reference)}
        for codec, name in [('avc', 'h264'), ('hevc', 'hevc'), ('av1', 'av1')]:
            with self.subTest(codec=codec):
                body = derive(parts, codec)
                probe = subprocess.check_output([
                    'ffprobe', '-v', 'error', '-show_entries', 'stream=codec_name,width,height',
                    '-of', 'json', 'pipe:0'], input=body, timeout=5)
                self.assertEqual(json.loads(probe)['streams'],
                                 [{'codec_name': name, 'width': 160, 'height': 90}])
                pixels = decode(body)
                frames, remainder = divmod(len(pixels), frame_size)
                self.assertEqual((frames, remainder), (50, 0))
                mse = sum((a - b)**2 for a, b in zip(reference, pixels)) / len(reference)
                psnr = 10 * math.log10(255**2 / mse) if mse else math.inf
                self.assertGreater(psnr, 30)
                self.assertLess(len(body), len(source))
                report[codec] = {'decoded_frames': frames, 'bytes': len(body),
                                 'yuv420p_psnr_db': round(psnr, 2)}
        print(json.dumps(report, indent=2))


if __name__ == '__main__':
    unittest.main()
