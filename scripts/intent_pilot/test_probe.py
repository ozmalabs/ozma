"""Check the measurement arithmetic independently of a running browser."""

import unittest

from memory import _compare, summarize_window


class WindowTest(unittest.TestCase):
    def test_irregular_samples(self):
        window = summarize_window([
            dict(elapsed_seconds=t, pss_mib=m, processes=2)
            for t, m in [(0.1, 10), (1.1, 12), (3.1, 8)]
        ])
        self.assertEqual(window['duration_seconds'], 3)
        self.assertEqual(window['integrated_pss_mib_seconds'], 31)
        self.assertEqual(window['median_pss_mib'], 10)

    def test_release_direction(self):
        def steady(mib):
            return summarize_window([dict(elapsed_seconds=t, pss_mib=mib, processes=3)
                                     for t in (0, 1, 2)])
        delta = _compare(steady(80), steady(75))
        self.assertEqual(delta['delta_integrated_pss_mib_seconds'], -10)
        self.assertEqual(delta['delta_median_processes'], 0)

    def test_empty_window_is_not_zero(self):
        with self.assertRaises(ValueError):
            summarize_window([])
