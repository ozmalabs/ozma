import runpy
import unittest
from pathlib import Path

adapter = runpy.run_path(str(Path(__file__).resolve().parents[2] / 'scripts/check_range_accounting.py'))
check, PREFIX = adapter['check'], adapter['PREFIX']


original = runpy.run_path(str(Path(__file__).with_name('test_range_playback.py')))
verify = original['verify']
raw = original['RESULT']
value = 'v1;positive=2;unique=2049;repeat=0;lru=4096,4,2,1,2049'
extended = PREFIX + value + '\n' + raw


class Adapter(unittest.TestCase):
    def test_defaults_and_opt_in(self):
        self.assertEqual('absent', check(raw, 2049, '0', verify))
        self.assertEqual(value, check(extended.replace('\n', '\r\n'), 2049, '0', verify))
        self.assertEqual('unavailable', check(extended.replace(value, 'unavailable'), 2049, '0', verify))

    def test_inconsistent_telemetry_is_advisory(self):
        for wrong in ['unknown', value.replace('repeat=0', 'repeat=1'), value.replace('2,1,2049', '2,2,4098')]:
            self.assertEqual('inconsistent', check(extended.replace(value, wrong), 2049, '0', verify))

    def test_preserves_playback_failures(self):
        for text, status in [(extended, '124'), (extended.replace('close=ok', 'close=bad'), '0'),
                             (extended.replace('CODE: -1', 'CODE: 0'), '0'), (extended + PREFIX + value, '0'),
                             (extended.replace('backward=2000', 'backward=6000'), '0')]:
            with self.assertRaises(ValueError):
                check(text, 2049, status, verify)

    def test_truncated_trace(self):
        line = extended.replace('3,3,2049,0,2049,1,1', '10,10,2056,0,2049,1,1').replace(
            '2049,1,-1;', '2049,1,-1' + ':0,1,1' * 5 + ';')
        metrics = 'v1;positive=9;unique=2049;repeat=7;lru=4096,4,9,1,2049'
        self.assertEqual(metrics, check(line.replace(value, metrics), 2049, '0', verify))
