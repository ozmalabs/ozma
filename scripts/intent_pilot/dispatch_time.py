"""Compare cold direct Node, automatic selection and forced engine sessions."""

import argparse
import itertools
import json
import subprocess
from hashlib import sha256
from pathlib import Path
from statistics import median
from time import perf_counter_ns

from dispatch_check import FILES, ROOT, session_digest, snapshot


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--binary', type=Path, required=True)
    args = cli.parse_args()
    report = json.loads((ROOT / 'results/measure.json').read_text())
    costs = {k: int(report['summary'][name]['steady_pss_kib_median'])
             for k, name in [('node', 'node'), ('native', 'rust')]}
    catalog = json.loads((ROOT / 'catalog.json').read_text())
    arms = ('direct', 'native', 'engine')
    runs = []
    for order in itertools.permutations(arms):
        sample = {}
        for arm in order:
            start = perf_counter_ns()
            if arm == 'direct':
                output = subprocess.check_output(['node', ROOT / 'worker.js'], timeout=10,
                                                 input=(ROOT / FILES['workload']).read_bytes())
                result = sha256(output).hexdigest()
            else:
                files = snapshot()
                decision, result = session_digest(args.binary, catalog, files, costs, enabled=arm == 'native')
                if decision['mode'] != arm:
                    raise AssertionError(decision)
            sample[arm] = (perf_counter_ns() - start) / 1e6
            if result != report['parity']['stdout_sha256']:
                raise AssertionError('output mismatch')
        runs.append(sample)
    print(json.dumps({'runs_ms': runs, 'median_ms': {k: median(r[k] for r in runs) for k in arms},
                      'selector_sha256': sha256(args.binary.read_bytes()).hexdigest()}, indent=2))


if __name__ == '__main__':
    main()
