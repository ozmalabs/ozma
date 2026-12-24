"""Paired Linux whole-tree PSS for standalone and retained JS runtimes."""

import itertools
import json
import platform
import subprocess
from pathlib import Path
from statistics import median
from time import perf_counter_ns

import psutil

HERE = Path(__file__).resolve().parent
RUST = HERE / 'view/target/release/pager'
NODE = HERE / 'node_pager.cjs'
ARMS = {'node': ['node', NODE], 'rust': [RUST], 'retained': ['node', NODE, 'forward', RUST]}


def workload():
    for index in range(1200):
        if index % 20 == 0:
            page, total = 1, 3 + (index // 20) % 7
            command = {'action': 'render', 'page': page, 'total': total}
            callback = None
        else:
            step = 1 if index % 20 <= 10 else -1
            command = {'action': 'next' if step > 0 else 'prev'}
            target = min(total, max(1, page + step))
            callback = target if target != page else None
            page = target
        yield (json.dumps(command).encode() + b'\n',
               {'page': page, 'total': total, 'status': f'Page {page} of {total}',
                'prev_disabled': page == 1, 'next_disabled': page == total,
                'callback': callback, 'mode': 'native'})


def sample(arm, cases):
    samples = []
    latencies = []
    with subprocess.Popen(ARMS[arm], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        try:
            root = psutil.Process(proc.pid)
            for i, (request, expected) in enumerate(cases, 1):
                before = perf_counter_ns()
                proc.stdin.write(request)
                proc.stdin.flush()
                response = proc.stdout.readline()
                elapsed = perf_counter_ns() - before
                if json.loads(response) != expected:
                    raise AssertionError((arm, i, response))
                if i > 200:
                    latencies.append(elapsed / 1000)
                if i in (400, 800, 1200):
                    tree = [root, *root.children(recursive=True)]
                    if len(tree) != (2 if arm == 'retained' else 1):
                        raise AssertionError('unexpected worker topology')
                    samples.append(sum(p.memory_full_info().pss for p in tree) / 1024)
        finally:
            proc.stdin.close()
            proc.wait(timeout=5)
    if proc.returncode:
        raise RuntimeError(arm)
    return {'pss_kib': samples, 'median_kib': median(samples),
            'median_us': median(latencies), 'p95_us': sorted(latencies)[949]}


def main():
    cases = list(workload())
    runs = [{arm: sample(arm, cases) for arm in order} for order in itertools.permutations(ARMS)]
    summary = {arm: {metric: median(run[arm][metric] for run in runs)
                     for metric in ('median_kib', 'median_us', 'p95_us')} for arm in ARMS}
    savings = {arm: [run['node']['median_kib'] - run[arm]['median_kib'] for run in runs]
               for arm in ('rust', 'retained')}
    print(json.dumps({'platform': platform.platform(), 'node': subprocess.check_output(['node', '-v'],
                      text=True).strip(), 'cases': len(cases), 'runs': runs, 'summary': summary,
                      'paired_savings_kib': savings}, indent=2))


if __name__ == '__main__':
    main()
