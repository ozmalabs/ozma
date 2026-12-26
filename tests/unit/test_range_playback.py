from pathlib import Path
from runpy import run_path
import unittest

verify = run_path(str(Path(__file__).resolve().parents[2] / 'scripts/check_range_playback.py'))['verify']
RESULT = ('INSTRUMENTATION_RESULT: range=passed\n'
          'INSTRUMENTATION_RESULT: evidence=duration=12021;red=600,3,242,3,5;forward=6000;'
          'green=6250,9,0,255,0;backward=2000;returned=2250,13,240,3,2;last=9000;'
          'blue=9300,20,0,4,244;size=2049;reads=3,3,2049,0,2049,1,1;'
          'trace=0,1024,1024:1024,2048,1025:2049,1,-1;probe=ok;reject=error,1;stop=ok;close=ok\n'
          'INSTRUMENTATION_CODE: -1\n')


class RangePlayback(unittest.TestCase):
    def test_short_read_and_eof(self):
        verify(RESULT, 2049)
        verify(RESULT.replace('\n', '\r\n').replace('error,1', 'io,2'), 2049)
        with self.assertRaises(ValueError):
            verify(RESULT, 2048)

    def test_invalid_evidence(self):
        for old, new in [('error,1', 'error,0'), ('close=ok', 'close=failed'), ('probe=ok', 'probe=bad'),
                         ('backward=2000', 'backward=6000'), ('2250,13', '2250,9'), ('240,3,2', '0,255,0'),
                         ('9300', '9000'), ('3,3,2049', '3,2,2049'), ('2048,1025', '2048,1024'),
                         ('2049,1,-1', '2049,1,0'), ('range=passed', 'range=failed'), ('CODE: -1', 'CODE: 0')]:
            with self.subTest(old=old), self.assertRaises(ValueError):
                verify(RESULT.replace(old, new), 2049)
