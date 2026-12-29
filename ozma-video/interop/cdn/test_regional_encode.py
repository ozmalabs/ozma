# SPDX-License-Identifier: AGPL-3.0-only
import json
import math
import subprocess
import unittest
from unittest.mock import patch

from regional_encode import encode


_SOURCE = ['ffmpeg', '-v', 'error', '-filter_threads', '1', '-f', 'lavfi',
           '-i', 'testsrc2=size=1920x1080:rate=30', '-frames:v', '16']
_RAW = ['-threads', '1', '-f', 'rawvideo', 'pipe:1']


def synthetic():
    with subprocess.Popen([*_SOURCE, '-pix_fmt', 'rgba', *_RAW], stdout=subprocess.PIPE) as src:
        with src.stdout:
            while frame := src.stdout.read(1920 * 1080 * 4):
                yield frame
        if src.wait(timeout=5):
            raise RuntimeError('synthetic source failed')


class RegionalEncode(unittest.TestCase):
    def test_validation(self):
        for ticks in [[],[1]*16,list(range(15,-1,-1)),list(range(1,16))+[9999]]:
            with self.assertRaisesRegex(ValueError,'invalid source ticks'):
                encode([], 'avc', 16, ticks=ticks)
        for codec, count in [('vp9', 16), ('avc', 15), ('avc', 61), ('avc', 16.0)]:
            with self.assertRaises(ValueError):
                encode([], codec, count)
        for frames in [[], [b'short'], [bytes(1920 * 1080 * 4)] * 17]:
            with self.assertRaises(ValueError):
                encode(frames, 'avc', 16)

    def test_deadline(self):
        with patch('regional_encode._SECONDS', 0.001), self.assertRaises(subprocess.TimeoutExpired):
            encode([bytes(1920 * 1080 * 4)] * 16, 'avc', 16)

    def test_playback(self):
        reference = subprocess.check_output([
            *_SOURCE, '-vf', 'format=rgba,scale=640:360:flags=area',
            '-pix_fmt', 'yuv420p', *_RAW], timeout=10)
        self.assertEqual(len(reference), 16 * 640 * 360 * 3 // 2)
        report = {}
        for codec, name in [('avc', 'h264'), ('hevc', 'hevc'), ('av1', 'av1')]:
            with self.subTest(codec=codec):
                body = encode(synthetic(), codec, 16)
                self.assertIn(b'moof', body)
                probe = subprocess.check_output([
                    'ffprobe', '-v', 'error', '-show_entries', 'stream=codec_name,width,height',
                    '-of', 'json', 'pipe:0'], input=body, timeout=5)
                self.assertEqual(json.loads(probe)['streams'],
                                 [{'codec_name': name, 'width': 640, 'height': 360}])
                pixels = subprocess.check_output([
                    'ffmpeg', '-v', 'error', '-xerror', '-threads', '1', '-i', 'pipe:0',
                    '-fps_mode', 'passthrough', '-pix_fmt', 'yuv420p', *_RAW], input=body, timeout=5)
                self.assertEqual(len(pixels), len(reference))
                mse = sum((x - y)**2 for x, y in zip(reference, pixels)) / len(reference)
                psnr = 10 * math.log10(255**2 / mse) if mse else math.inf
                self.assertGreater(psnr, 30)
                report[codec] = {'bytes': len(body), 'yuv420p_psnr_db': round(psnr, 2)}
        print(json.dumps(report, indent=2))


if __name__ == '__main__':
    unittest.main()
