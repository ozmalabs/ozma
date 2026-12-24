"""Group CLI timings by test file; concurrent tests overlap in wall time."""

import argparse
import json
from collections import defaultdict
from pathlib import Path
from statistics import median

from compare import stats

HERE = Path(__file__).resolve().parent


def summarize(report):
    rows = stats(report)
    times = defaultdict(list)
    for mod, cases in report['identities'].items():
        for run in report['runs']:
            totals = defaultdict(float)
            for name, ms in zip(sorted(cases), run[mod]['test_ms'], strict=True):
                if ms is None:
                    raise ValueError('missing test duration: ' + name)
                totals[mod + '/' + name.split(' :: ', 1)[0]] += ms
            for name, ms in totals.items():
                times[name].append(round(ms, 4))
    return {'mods': rows, 'wall_s': report['wall_s'], 'changed': report['changed'],
            'test_file_ms': {k: median(v) for k, v in times.items()},
            'peak_processes': {k: v['max_processes'] for k, v in report['profile'].items()}}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('reports', nargs='+', type=Path)
    args = cli.parse_args()
    original = json.loads((HERE / 'baseline.json').read_bytes())
    summary = {}
    for path in args.reports:
        report = json.loads(path.read_bytes())
        for key in ['revision', 'binary_sha256', 'typescript', 'files', 'identities']:
            if report[key] != original[key]:
                raise ValueError((path, key))
        row = summarize(report)
        print(report['variant'], row['mods']['total'], row['mods']['diff'])
        summary[report['variant']] = row
    (HERE / 'attribution.json').write_text(json.dumps(summary, indent=2, sort_keys=True) + '\n')


if __name__ == '__main__':
    main()
