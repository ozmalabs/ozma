# SPDX-License-Identifier: AGPL-3.0-only
"""Independent decode and timing checks for the optional PyAV worker."""
from fractions import Fraction
import json
import subprocess
import unittest

try:
    from stream_encode import encode_stream
except ModuleNotFoundError as exc:
    if exc.name != 'av':
        raise
    raise unittest.SkipTest('requires PyAV') from exc


def boxes(body):
    offset = 0
    while offset < len(body):
        size = int.from_bytes(body[offset:offset+4], 'big')
        if not 8 <= size <= len(body) - offset:
            raise ValueError('invalid MP4 box')
        yield body[offset+4:offset+8]
        offset += size


class StreamEncodeTests(unittest.TestCase):
    def test_live_batches(self):
        ticks = [2**63 + i*2 + i%2 for i in range(120)]

        def frames():
            for batch in range(0, 120, 20):
                for i in range(batch, batch+20):
                    yield ticks[i], bytes([i, 64, 192, 255]) * (1920*1080)

        names = {'avc': 'h264', 'hevc': 'hevc', 'av1': 'av1'}
        outputs = encode_stream(frames(), list(names), lambda: None)
        self.assertEqual(outputs.keys(), names.keys())
        for codec, body in outputs.items():
            with self.subTest(codec=codec):
                atoms = list(boxes(body))
                self.assertEqual(atoms.count(b'moov'), 1)
                self.assertGreater(atoms.count(b'moof'), 1)
                self.assertEqual(atoms.count(b'moof'), atoms.count(b'mdat'))
                probe = json.loads(subprocess.check_output([
                    'ffprobe', '-v', 'error', '-threads', '1', '-show_entries',
                    'stream=codec_name,time_base,width,height:frame=pts', '-of', 'json', 'pipe:0'],
                    input=body, timeout=20))
                stream, = probe['streams']
                self.assertEqual(stream['codec_name'], names[codec])
                self.assertEqual((stream['width'], stream['height']), (640, 360))
                unit = Fraction(stream['time_base']) * 60
                self.assertEqual([f['pts'] * unit for f in probe['frames']],
                                 [tick - ticks[0] for tick in ticks])
                luma = subprocess.check_output([
                    'ffmpeg', '-v', 'error', '-xerror', '-threads', '1', '-i', 'pipe:0',
                    '-vf', 'extractplanes=y,crop=1:1', '-fps_mode', 'passthrough',
                    '-threads', '1', '-f', 'rawvideo', '-'], input=body, timeout=20)
                self.assertEqual(len(luma), len(ticks))
                self.assertGreater(luma[-1] - luma[0], 20)

    def test_withdrawal(self):
        consumed = []

        def frames():
            for i in range(5):
                consumed.append(i)
                yield i, bytes(1920*1080*4)

        def check():
            if len(consumed) == 3:
                raise PermissionError('withdrawn')

        with self.assertRaises(PermissionError):
            encode_stream(frames(), ['avc'], check)
        self.assertEqual(consumed, [0, 1, 2])

    def test_bad_inputs(self):
        raw = bytes(1920*1080*4)
        for codecs, frames in [([], []), (['avc', 'avc'], []), (['unknown'], []),
                               (['avc'], []), (['avc'], [(1, b'')]),
                               (['avc'], [(1, raw), (1, raw)]), (['avc'], [(False, raw)])]:
            with self.assertRaises(ValueError):
                encode_stream(frames, codecs, lambda: None)


if __name__ == '__main__':
    unittest.main()
