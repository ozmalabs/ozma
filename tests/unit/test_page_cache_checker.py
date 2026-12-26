from pathlib import Path
import unittest
import runpy

check = runpy.run_path(str(Path(__file__).resolve().parents[2] / 'scripts/check_page_cache.py'))['check']

RAW = '''INSTRUMENTATION_RESULT: range=passed
INSTRUMENTATION_RESULT: evidence=duration=12021;red=600,6,240,3,2;forward=6000;green=6300,10,5,248,2;backward=2000;returned=2300,14,245,5,1;last=9000;blue=9300,19,3,1,242;size=25829;reads=2,26,25829,0,25829,1,1;trace=0,65536,25829:25829,1,-1;probe=ok;reject=error,1;stop=ok;close=ok
INSTRUMENTATION_RESULT: accounting=v1;positive=1;unique=25829;repeat=0;lru=4096,4,7,7,25829
INSTRUMENTATION_RESULT: cache=v1;checked=1,25829;actual=4096,4,7,7,25829;hits=0;evictions=3;peak=4;resident=0
INSTRUMENTATION_CODE: -1
'''


class CacheChecker(unittest.TestCase):
    def verify(self, raw, status='0'):
        return check(raw, 25829, status)

    def test_no_hit_requirement(self):
        self.assertIn('hits=0', self.verify(RAW))
        lines = RAW.splitlines()
        self.verify('\r\n'.join(lines[:4][::-1] + lines[4:]))

    def test_requires_exact_accounting_and_cleanup(self):
        for old, new in [('checked=1', 'checked=2'), ('actual=4096,4,7,7', 'actual=4096,4,7,6'),
                         ('hits=0', 'hits=1'), ('evictions=3', 'evictions=4'), ('peak=4', 'peak=3'),
                         ('resident=0', 'resident=1'), ('repeat=0', 'repeat=9'), ('cache=', 'bogus='),
                         ('close=ok', 'close=failed'), ('backward=2000', 'backward=6000'), ('-1\n', '0\n')]:
            with self.subTest(old=old), self.assertRaises(ValueError):
                self.verify(RAW.replace(old, new))

    def test_incomplete_duplicate_timeout(self):
        for raw, status in [(RAW, '124'), (RAW + RAW, '0'), ('', '0'), ('\n'.join(RAW.splitlines()[1:]), '0')]:
            with self.assertRaises(ValueError):
                self.verify(raw, status)
