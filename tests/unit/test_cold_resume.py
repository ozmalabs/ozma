import unittest
from pathlib import Path
from runpy import run_path

verify = run_path(str(Path(__file__).resolve().parents[2] / 'scripts/check_cold_resume.py'))['verify']

DIGEST = 'ab' * 32
PREFIX = f'INSTRUMENTATION_RESULT: evidence=writer=111,10000;written=16000;sha256={DIGEST};duration=12021;saved=5080;'
SAVE = ('INSTRUMENTATION_RESULT: cold=save-passed\n' + PREFIX + 'initial=0;red=610,6,241,3,2;green=5040,48,8,250,2;'
        'stop=ok;release=ok\nINSTRUMENTATION_CODE: -1\n')
RESUME = (PREFIX + 'reader=222,17000;initial=0;seek=5100;playing=5120;green=6250,10,2,247,4;blue=8340,30,2,4,248;'
          'stop=ok;release=ok\nINSTRUMENTATION_RESULT: cold=resume-passed\nINSTRUMENTATION_CODE: -1\n')


class PairedResults(unittest.TestCase):
    def test_reordered_crlf(self):
        verify(SAVE, RESUME.replace('\n', '\r\n'), DIGEST, 0, 0)

    def test_status_pairing_and_resource(self):
        for args in [(SAVE, RESUME, DIGEST, 124, 0), (SAVE, RESUME, DIGEST, 0, 1),
                     (RESUME, SAVE, DIGEST, 0, 0), (SAVE, RESUME, 'cd' * 32, 0, 0),
                     (SAVE, '', DIGEST, 0, 0), (SAVE + SAVE, RESUME, DIGEST, 0, 0)]:
            with self.assertRaises(ValueError):
                verify(*args)

    def test_rejects_stale_or_malformed_evidence(self):
        for old, new in [('222,17000', '111,17000'), ('17000', '16000'), ('17000', '196001'),
                         ('5080', '5081'), ('5120', '0'), ('5100', '6000'), ('8340,30', '8340,10'),
                         ('247', '0'), ('release=ok', 'release=failed'), ('initial=0', 'initial=0;initial=0'),
                         ('-1', '0'), ('resume-passed', 'failed')]:
            with self.subTest(old=old, new=new), self.assertRaises(ValueError):
                verify(SAVE, RESUME.replace(old, new), DIGEST, 0, 0)
