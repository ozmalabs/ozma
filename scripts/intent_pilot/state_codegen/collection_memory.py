"""Aggregate Linux PSS with two distinct application images active together."""

import argparse
import itertools
import selectors
import subprocess
from contextlib import ExitStack
from pathlib import Path
from statistics import median
from time import perf_counter_ns

import pilot as p
from collection_check import OUT, ROOT
from specialized import save


def populate(proc, data, expected):
    # Feed small blocks and drain every response before taking the next block.
    with selectors.DefaultSelector() as selector:
        selector.register(proc.stdout, selectors.EVENT_READ)
        for i in range(0, len(data), 64):
            proc.stdin.write(b''.join(data[i:i + 64]))
            proc.stdin.flush()
            block = bytearray()
            while block.count(b'\n') < len(data[i:i + 64]):
                if not selector.select(5):
                    raise TimeoutError('populate')
                chunk = proc.stdout.read1(8192)
                if not chunk:
                    raise RuntimeError('worker exited')
                block.extend(chunk)
            p.check('block', bytes(block), b''.join(expected[i:i + 64]))


def snapshot(processes):
    result = []
    for proc in processes:
        text = Path(f'/proc/{proc.pid}/smaps_rollup').read_text()
        result.append(next(int(s.split()[1]) for s in text.splitlines() if s.startswith('Pss:')))
    return result


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--bun', default='bun')
    args = cli.parse_args()
    apps = [ROOT / 'queue', ROOT / 'products']
    inputs = [(folder / 'events.jsonl').read_bytes() for folder in apps]
    expected = [p.run(['node', folder / 'app.mjs'], data) for folder, data in zip(apps, inputs, strict=True)]
    results = {}
    warm = {}
    for i, folder in enumerate(apps):
        commands = {'node': ['node', folder / 'app.mjs'], 'bun': [args.bun, folder / 'app.mjs'],
                    'native': [folder / 'worker']}
        timings = {arm: [] for arm in commands}
        # Keep the same evolving state in all three processes. A second
        # application of the stream starts with a populated table.
        repeated = p.run(commands['node'], inputs[i] * 13).splitlines(keepends=True)
        lines = inputs[i].splitlines(keepends=True)
        orders = list(itertools.permutations(commands))
        with ExitStack() as stack:
            workers = {}
            for arm, cmd in commands.items():
                proc = stack.enter_context(subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE))
                stack.callback(proc.kill)
                workers[arm] = proc
            for n in range(13):
                reference = repeated[n * len(lines):(n + 1) * len(lines)]
                for arm in orders[n % len(orders)]:
                    start = perf_counter_ns()
                    populate(workers[arm], lines, reference)
                    if n:
                        timings[arm].append(p.elapsed(start))
            for proc in workers.values():
                if proc.communicate(timeout=5)[0] or proc.returncode:
                    raise RuntimeError('unclean warm exit')
        warm[folder.name] = {'median_ms': {arm: median(v) for arm, v in timings.items()}, 'samples': timings,
                             'trace': p.digest(b''.join(repeated))}
    save(OUT / 'warm.json', warm)
    print({name: row['median_ms'] for name, row in warm.items()})
    for name, host in [('node', 'node'), ('bun', args.bun), ('native', None)]:
        trials = []
        for repeat in range(3):
            with ExitStack() as stack:
                processes = []
                for i in [repeat % 2, 1 - repeat % 2]:
                    command = [host, apps[i] / 'app.mjs'] if host else [apps[i] / 'worker']
                    proc = stack.enter_context(subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE))
                    stack.callback(proc.kill)
                    processes.append(proc)
                    populate(proc, inputs[i].splitlines(keepends=True), expected[i].splitlines(keepends=True))
                samples = snapshot(processes)
                if repeat % 2:
                    samples.reverse()
                trials.append({'queue': samples[0], 'products': samples[1], 'total': sum(samples)})
                for proc in processes:
                    if proc.communicate(timeout=5)[0] or proc.returncode:
                        raise RuntimeError('unexpected output')
        results[name] = {'pss_kib': trials, 'median_total': median(t['total'] for t in trials)}
    save(OUT / 'memory.json', results)
    print(results)


if __name__ == '__main__':
    main()
