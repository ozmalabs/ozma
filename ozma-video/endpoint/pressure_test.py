import json
import unittest
from unittest.mock import patch

import pressure


class PressureTest(unittest.TestCase):
    def test_fault_fields(self):
        stat = b'123 (private ) name) S 1 2 3 4 5 6 17 99 23 88 ' + b'0 ' * 12
        with patch.object(pressure, '_read', side_effect=lambda p: stat if p.endswith('/stat') else b''), \
                patch.object(pressure.os, 'listdir', return_value=[]):
            _, counters = pressure._tree()
        metrics = {key: value for (_, key), value in counters.items()}
        self.assertEqual(metrics['minorFaults'], 17)
        self.assertEqual(metrics['majorFaults'], 23)

    def test_intervals(self):
        def snapshot(faults, waits):
            counters = {('private', 'minorFaults'): faults, ('private', 'majorFaults'): 2}
            for i, ms in enumerate(waits):
                counters[(('private', i), 'waitNs')] = ms * 1_000_000
            return {}, counters

        snapshots = [snapshot(10, [100] * 6), snapshot(13, range(101, 107)),
                     snapshot(14, [102, 90]), snapshot(14, [])]
        # Drive the worker synchronously with a wall-clock step backwards.
        with patch.object(pressure, '_tree', side_effect=snapshots), \
                patch.object(pressure, '_system', return_value=({}, {})), \
                patch.object(pressure, 'Thread'), patch.object(pressure, 'Event') as event, \
                patch.object(pressure, 'monotonic', side_effect=[10, 10, 10.25, 10.25, 10.5, 10.5, 10.75]), \
                patch.object(pressure, 'time_ns', side_effect=[2000000000, 1000000000, 1250000000]):
            event.return_value.wait.side_effect = [False, False, True]
            monitor = pressure.Pressure()
            monitor.start()
            monitor._run()
            report = monitor.stop()

        first, second, missing = report['samples']
        self.assertEqual(first['topThreadWaitMs'], [6, 5, 4, 3, 2])
        self.assertEqual(first['schedWaitMs'], 21)
        self.assertEqual(second['topThreadWaitMs'], [1])
        self.assertEqual(second['minorFaults'], 1)
        self.assertEqual((second['monotonicMs'], second['wallMs'], second['atMs']), (10500, 1000, 500))
        self.assertNotIn('topThreadWaitMs', missing)
        self.assertNotIn('maxThreadWaitMs', missing)
        self.assertEqual(report['totals'], {'minorFaults': 4, 'majorFaults': 0, 'schedWaitMs': 22})
        self.assertEqual(report['peaks']['maxThreadWaitMs'], 6)
        self.assertNotIn('wallMs', report['peaks'])
        self.assertNotIn('private', json.dumps(report))


if __name__ == '__main__':
    unittest.main()
