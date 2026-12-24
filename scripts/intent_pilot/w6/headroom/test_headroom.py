#!/usr/bin/env python3
"""Unit tests for headroom policy, metrics and report helpers."""

import sys
sys.dont_write_bytecode = True

import json
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from metrics import (  # noqa: E402
    compare_windows,
    evaluate_scenario,
    sanitize_path,
    summarize_window,
)
from policy import classify_page, describe_eligibility, origin_of  # noqa: E402


def window(pss_values, processes=5):
    samples = [
        {'elapsed_seconds': float(index), 'pss_mib': value, 'processes': processes}
        for index, value in enumerate(pss_values)
    ]
    return summarize_window(samples)


def aa_pair(pair, abs_delta):
    return {
        'pair': pair,
        'delta_integrated_pss_mib_seconds': abs_delta,
        'abs_delta_integrated_pss_mib_seconds': abs_delta,
    }


def release_pair(pair, saving):
    return {'pair': pair, 'saved_integrated_pss_mib_seconds': saving}


class PolicyTests(unittest.TestCase):
    def setUp(self):
        self.origins = {'http://127.0.0.1:1234'}

    def test_origin_normalization(self):
        self.assertEqual(origin_of('http://127.0.0.1:1234/path?x=1'),
                         'http://127.0.0.1:1234')
        self.assertIsNone(origin_of('data:text/html,hi'))
        self.assertIsNone(origin_of('about:blank'))

    def test_eligible_fixture(self):
        result = classify_page('http://127.0.0.1:1234', self.origins)
        self.assertEqual(result, {'eligible': True, 'reasons': []})

    def test_protected_dirty_edit_retained(self):
        result = classify_page(
            'http://127.0.0.1:1234', self.origins, dirty_edit=True)
        self.assertFalse(result['eligible'])
        self.assertIn('dirty-edit', result['reasons'])

    def test_protected_page_retained(self):
        result = classify_page(
            'http://127.0.0.1:1234', self.origins, protected=True)
        self.assertFalse(result['eligible'])
        self.assertIn('protected-page', result['reasons'])

    def test_unknown_origin_retained(self):
        result = classify_page(None, self.origins)
        self.assertFalse(result['eligible'])
        self.assertIn('unknown-origin', result['reasons'])

    def test_other_origin_retained(self):
        result = classify_page('http://127.0.0.1:9999', self.origins)
        self.assertFalse(result['eligible'])
        self.assertIn('unknown-origin', result['reasons'])

    def test_fixed_background_retained(self):
        result = classify_page(
            'http://127.0.0.1:1234', self.origins, role='fixed-background')
        self.assertFalse(result['eligible'])
        self.assertIn('not-foreground', result['reasons'])

    def test_unknown_state_retained(self):
        result = classify_page(
            'http://127.0.0.1:1234', self.origins, unknown_state=True)
        self.assertFalse(result['eligible'])
        self.assertIn('unknown-state', result['reasons'])

    def test_describe_keeps_context(self):
        result = describe_eligibility(
            'http://127.0.0.1:1234', self.origins, role='foreground')
        self.assertEqual(result['origin'], 'http://127.0.0.1:1234')
        self.assertEqual(result['role'], 'foreground')


class MetricsTests(unittest.TestCase):
    def test_window_integration_and_summary(self):
        summary = window([10.0, 20.0, 10.0], processes=7)
        self.assertEqual(summary['sample_count'], 3)
        self.assertEqual(summary['duration_seconds'], 2.0)
        self.assertAlmostEqual(summary['integrated_pss_mib_seconds'], 30.0)
        self.assertEqual(summary['median_pss_mib'], 10.0)
        self.assertEqual(summary['peak_pss_mib'], 20.0)
        self.assertEqual(summary['median_processes'], 7)
        self.assertEqual(len(summary['samples']), 3)

    def test_compare_windows(self):
        first = window([10.0, 10.0])
        second = window([20.0, 20.0])
        delta = compare_windows(first, second)
        self.assertEqual(delta['delta_integrated_pss_mib_seconds'], 10.0)
        self.assertEqual(delta['delta_median_pss_mib'], 10.0)

    def test_continue_when_median_saving_exceeds_max_aa(self):
        aa = [aa_pair(i + 1, value) for i, value in enumerate([2.0, 3.0, 1.5, 2.5, 2.0, 1.0])]
        release = [release_pair(i + 1, value) for i, value in enumerate([8.0, 9.0, 7.0, 10.0, 8.5, 8.0])]
        summary = evaluate_scenario('cross-site', aa, release)
        self.assertFalse(summary['noise_stop'])
        self.assertTrue(summary['median_savings_exceeds_largest_abs_aa'])
        self.assertEqual(summary['decision'], 'continue')
        self.assertEqual(summary['largest_abs_aa_delta_integrated_pss_mib_seconds'], 3.0)
        self.assertEqual(summary['median_release_savings_integrated_pss_mib_seconds'], 8.25)
        self.assertEqual(summary['pairs_exceeding_largest_abs_aa_difference'], 6)

    def test_stop_when_median_saving_within_max_aa(self):
        aa = [aa_pair(i + 1, value) for i, value in enumerate([5.0, 4.0, 3.0, 2.0, 1.0, 1.0])]
        release = [release_pair(i + 1, value) for i, value in enumerate([1.0, 2.0, 3.0, 4.0, 2.0, 1.0])]
        summary = evaluate_scenario('same-site', aa, release)
        self.assertTrue(summary['noise_stop'])
        self.assertTrue(summary['stop_memory_experiment'])
        self.assertEqual(summary['decision'], 'stop-noise')
        self.assertFalse(summary['median_savings_exceeds_largest_abs_aa'])

    def test_equal_to_max_aa_is_stop(self):
        aa = [aa_pair(i, 5.0) for i in range(6)]
        release = [release_pair(i, 5.0) for i in range(6)]
        summary = evaluate_scenario('edge', aa, release)
        self.assertTrue(summary['noise_stop'])
        self.assertEqual(summary['decision'], 'stop-noise')

    def test_negative_release_does_not_masquerade_as_saving(self):
        aa = [aa_pair(i, 2.0) for i in range(6)]
        release = [release_pair(i, -9.0) for i in range(6)]
        summary = evaluate_scenario('negative', aa, release)
        self.assertEqual(summary['median_release_savings_integrated_pss_mib_seconds'], -9.0)
        self.assertEqual(summary['median_abs_release_savings_magnitude_integrated_pss_mib_seconds'], 9.0)
        self.assertTrue(summary['noise_stop'])
        self.assertEqual(summary['decision'], 'stop-noise')

    def test_mixed_sign_release_uses_median_signed_saving(self):
        aa = [aa_pair(i, 10.0) for i in range(6)]
        release = [release_pair(i, value)
                   for i, value in enumerate([-9.0, -9.0, -9.0, 20.0, 20.0, 20.0])]
        summary = evaluate_scenario('mixed', aa, release)
        self.assertEqual(summary['median_release_savings_integrated_pss_mib_seconds'], 5.5)
        self.assertEqual(summary['median_abs_release_savings_magnitude_integrated_pss_mib_seconds'], 14.5)
        self.assertTrue(summary['noise_stop'])

    def test_json_serializable_reports(self):
        aa = [aa_pair(i, 1.0) for i in range(6)]
        release = [release_pair(i, 3.0) for i in range(6)]
        json.dumps(evaluate_scenario('x', aa, release))

    def test_sanitize_path_hides_home(self):
        home = Path.home()
        self.assertEqual(str(sanitize_path(str(home / 'bin' / 'chrome'))),
                         '$HOME/bin/chrome')


if __name__ == '__main__':
    unittest.main(verbosity=2)
