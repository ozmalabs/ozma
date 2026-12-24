"""Window summaries, matched-pair decision rule, and report sanitization."""

import os
from statistics import mean, median


def summarize_window(samples):
    """Summarize a 1 Hz steady window without discarding raw samples."""
    if not samples:
        raise ValueError('no samples in window')
    if len(samples) < 2:
        raise ValueError('at least two samples are required for integration')
    integrated = 0.0
    for first, second in zip(samples, samples[1:]):
        dt = second['elapsed_seconds'] - first['elapsed_seconds']
        if dt < 0:
            raise ValueError('sample timestamps went backwards')
        integrated += (first['pss_mib'] + second['pss_mib']) / 2.0 * dt
    pss_values = [point['pss_mib'] for point in samples]
    process_values = [point['processes'] for point in samples]
    return {
        'duration_seconds': round(samples[-1]['elapsed_seconds'] - samples[0]['elapsed_seconds'], 3),
        'sample_count': len(samples),
        'integrated_pss_mib_seconds': round(integrated, 3),
        'median_pss_mib': round(median(pss_values), 3),
        'peak_pss_mib': round(max(pss_values), 3),
        'min_processes': min(process_values),
        'max_processes': max(process_values),
        'mean_processes': round(mean(process_values), 2),
        'median_processes': median(process_values),
        'samples': list(samples),
    }


def compare_windows(first, second):
    return {
        'delta_integrated_pss_mib_seconds': round(
            second['integrated_pss_mib_seconds'] - first['integrated_pss_mib_seconds'], 3),
        'delta_median_pss_mib': round(second['median_pss_mib'] - first['median_pss_mib'], 3),
        'delta_median_processes': round(
            second['median_processes'] - first['median_processes'], 3),
    }


def evaluate_scenario(name, aa_pairs, release_pairs):
    """Apply the frozen E0 noise rule to one topology.

    Explicit rule: the median matched-release saving in integrated PSS
    (MiB*seconds, before minus after) must strictly exceed the largest
    absolute matched A/A difference. Negative savings (a release that costs
    memory) never count as headroom. Otherwise stop the memory experiment for
    this workload.
    """
    aa_abs = [abs(pair['abs_delta_integrated_pss_mib_seconds']) for pair in aa_pairs]
    signed_savings = [pair['saved_integrated_pss_mib_seconds'] for pair in release_pairs]
    abs_savings = [abs(value) for value in signed_savings]
    if not aa_abs or not abs_savings:
        raise ValueError('both A/A and release pairs are required')
    max_abs_aa = max(aa_abs)
    median_abs_magnitude = median(abs_savings)
    median_savings = median(signed_savings)
    exceed_count = sum(1 for saving in signed_savings if saving > max_abs_aa)
    noise_stop = not (median_savings > max_abs_aa)
    return {
        'name': name,
        'aa_abs_delta_integrated_pss_mib_seconds': aa_abs,
        'release_signed_savings_integrated_pss_mib_seconds': signed_savings,
        'release_abs_savings_integrated_pss_mib_seconds': abs_savings,
        'largest_abs_aa_delta_integrated_pss_mib_seconds': max_abs_aa,
        'median_release_savings_integrated_pss_mib_seconds': median_savings,
        'median_signed_release_savings_integrated_pss_mib_seconds': median_savings,
        'median_abs_release_savings_magnitude_integrated_pss_mib_seconds': median_abs_magnitude,
        'median_savings_exceeds_largest_abs_aa': median_savings > max_abs_aa,
        'median_abs_savings_exceeds_largest_abs_aa': median_savings > max_abs_aa,
        'pairs_exceeding_largest_abs_aa_difference': exceed_count,
        'matched_pairs': len(abs_savings),
        'noise_stop': noise_stop,
        'stop_memory_experiment': noise_stop,
        'decision': 'stop-noise' if noise_stop else 'continue',
        'decision_reason': (
            'median release savings did not exceed the largest absolute matched A/A variation; stop the memory experiment for this workload'
            if noise_stop else
            'median release savings exceeded the largest absolute matched A/A variation; continue on this workload'
        ),
    }


def sanitize_path(path):
    if not path:
        return None
    expanded = os.path.abspath(os.path.expanduser(str(path)))
    home = os.path.expanduser('~')
    if expanded == home or expanded.startswith(home + os.sep):
        return '$HOME' + expanded[len(home):]
    return expanded
