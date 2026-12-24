"""Summarize a Claude Code run or compare a candidate with matching upstream coverage."""

import argparse
import json
from collections import Counter
from pathlib import Path
from statistics import median


def validate(report):
    identities = report['identities']
    files = set()
    counts = Counter()
    for mod, cases in identities.items():
        for key, status in cases.items():
            files.add(f'mods/{mod}/' + key.split(' :: ', 1)[0])
            counts[status] += 1
    if files != set(report['files']):
        raise ValueError(f'file coverage drift: {files.symmetric_difference(report["files"])}')
    for run in [*report['runs'], report['profile']]:
        if run.keys() != identities.keys():
            raise ValueError('missing mod')
        for mod, row in run.items():
            if row['exit'] or len(row['test_ms']) != len(identities[mod]):
                raise ValueError(f'incomplete run: {mod}')
    if set(counts) != {'pass'}:
        raise ValueError(f'non-passing tests: {counts}')
    return counts['pass']


def stats(report):
    runs = report['runs']
    rows = {}
    for mod, cases in report['identities'].items():
        rows[mod] = {'passed': len(cases), 'wall_s': median(run[mod]['wall_s'] for run in runs),
                     'cpu_s': median(run[mod]['cpu_s'] for run in runs),
                     'peak_tree_pss_mib': round(report['profile'][mod]['peak_tree_pss_kib'] / 1024, 2)}
    rows['total'] = {'passed': validate(report), 'wall_s': median(report['wall_s']),
                     'cpu_s': round(median(sum(row['cpu_s'] for row in run.values()) for run in runs), 4),
                     'peak_tree_pss_mib': max(row['peak_tree_pss_mib'] for row in rows.values())}
    return rows


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--baseline', type=Path, default=Path(__file__).with_name('baseline.json'))
    cli.add_argument('--candidate', type=Path)
    args = cli.parse_args()
    base = json.loads(args.baseline.read_bytes())
    result = stats(base)
    if args.candidate:
        candidate = json.loads(args.candidate.read_bytes())
        for key in ['revision', 'files', 'identities', 'typescript']:
            if candidate[key] != base[key]:
                raise ValueError(f'incompatible {key}')
        other = stats(candidate)
        for mod, row in result.items():
            row['candidate'] = other[mod]
            row['wall_speedup'] = round(row['wall_s'] / other[mod]['wall_s'], 3)
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
