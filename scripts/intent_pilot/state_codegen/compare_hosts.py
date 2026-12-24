"""Side-by-side Node, Bun and native experiments against the pinned M and L workloads."""

import argparse
import itertools
import json
import math
import random
import shutil
import subprocess
from contextlib import ExitStack
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from time import perf_counter_ns

import pilot as p
from shared import APPS, NODE, OUT, ROOT, sample_pss
from shared_warm import HOST, exchange
from specialized import regression_streams, save

BLOCK_HOST = """import readline from 'node:readline';
let pending = '', count = 0;
readline.createInterface({input:process.stdin}).on('line',line=>{
  pending += JSON.stringify(step(...JSON.parse(line)))+'\\n';
  if (++count === 256) { process.stdout.write(pending); pending = ''; count = 0; }
});
"""


def measure(commands, data, expected):
    samples = {arm: [] for arm in commands}
    orders = list(itertools.permutations(commands))
    for order in orders * (2 if len(commands) == 3 else 1):
        for arm in order:
            start = perf_counter_ns()
            actual = p.run(commands[arm], data)
            samples[arm].append(p.elapsed(start))
            p.check(arm, actual, expected)
    return {'runs_ms': samples, 'median_ms': {k: median(v) for k, v in samples.items()},
            'input': p.digest(data), 'stdout': p.digest(expected)}


def warm(commands, expected_hash):
    samples = {arm: [] for arm in commands}
    orders = list(itertools.permutations(commands))
    trace = bytearray()
    with ExitStack() as stack:
        procs = {}
        for arm, cmd in commands.items():
            proc = stack.enter_context(subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE))
            stack.callback(proc.kill)
            procs[arm] = proc
        for index in range(25):
            data = ''.join(f'[{(i+index)%5},{i%3}]\n' for i in range(256)).encode()
            outputs = {}
            for arm in orders[index % len(orders)]:
                elapsed, outputs[arm] = exchange(procs[arm], data)
                if index:
                    samples[arm].append(elapsed)
            for arm, output in outputs.items():
                p.check(arm, output, outputs['node'])
            trace.extend(outputs['node'])
        for proc in procs.values():
            if proc.communicate(timeout=5)[0] or proc.returncode:
                raise AssertionError('unclean exit')
    if p.digest(trace) != expected_hash:
        raise AssertionError('previous warm trace drift')
    return {'runs_ms': samples, 'median_ms': {k: median(v) for k, v in samples.items()}, 'stdout': expected_hash}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bun', default='bun')
    parser.add_argument('--python', type=Path, required=True)
    args = parser.parse_args()
    p.run(['cargo', 'build', '--release', '--offline', '--quiet'])
    hosts = {'node': 'node', 'bun': args.bun}
    report = json.loads((OUT / 'report.json').read_bytes())
    previous = json.loads((OUT / 'warm.json').read_bytes())
    results = {'versions': {k: p.run([v, '--version']).decode().strip() for k, v in hosts.items()},
               'apps': {}, 'reducer': {}}
    with TemporaryDirectory(dir=ROOT) as d:
        folder = Path(d)
        batch = folder / 'batch.mjs'
        live = folder / 'live.mjs'
        batch.write_text(NODE)
        for index, name in enumerate(['meter', 'inventory', 'tracker', 'invoice']):
            source = (APPS / f'{name}.js').read_bytes()
            binary = ROOT / name
            fixture = report[name]['plain']
            if (p.digest(source) != fixture['source']
                    or p.digest(binary.read_bytes()) != report['local_catalog'][name]['pins']['main']):
                raise AssertionError('artifact drift')
            (folder / 'app.mjs').write_bytes(source + b'\nexport {step};')
            live.write_bytes(source + b'\n' + HOST.encode())
            rng = random.Random(8732 + index)
            data = ''.join(f'[{rng.randrange(1, 20)},{rng.randrange(1, 9)}]\n' for _ in range(4000)).encode()
            expected = p.run(['node', batch], data)
            if p.digest(data) != fixture['input'] or p.digest(expected) != fixture['stdout']:
                raise AssertionError('previous batch trace drift')
            commands = {k: [v, batch] for k, v in hosts.items()} | {'native': [binary, '--batch']}
            interactive = {k: [v, live] for k, v in hosts.items()} | {'native': [binary]}
            fresh = measure(commands, data, expected)
            steady = warm(interactive, previous['trials'][name]['stdout'])
            live.write_bytes(source + b'\n' + BLOCK_HOST.encode())
            # Give both JS hosts one write per 256 results. Use a matching
            # block-flushing build of the same native graph for this arm.
            block = folder / 'block'
            graph = folder / 'graph.json'
            save(graph, p.graph(Path(args.python).absolute(), source.decode()))
            generated = json.loads(p.run([p.GEN, graph, block, '--shared-block']))
            original = fixture['catalog']['sources']
            if any(generated['catalog']['sources'][k] != v for k, v in original.items() if k != 'main'):
                raise AssertionError('shared helper changed')
            build = json.loads(p.run([p.GEN.with_name('functions'), block, ROOT / 'catalog']))
            block_bin = Path(build['binary'])
            if p.digest(block_bin.read_bytes()) != build['pins']['main']:
                raise AssertionError('block worker drift')
            blocked = warm(interactive | {'native': [block_bin]}, previous['trials'][name]['stdout'])
            blocked['native_pins'] = build['pins']
            shutil.rmtree(block)
            live.write_bytes(source + b'\n' + HOST.encode())
            partial = b''.join(data.splitlines(keepends=True)[:128])
            output = b''.join(expected.splitlines(keepends=True)[:128])
            mem = {arm: [sample_pss(cmd, partial, output) for _ in range(3)] for arm, cmd in interactive.items()}
            cost = fixture['generate_ms'] + fixture['build_ms']
            gain = fresh['median_ms']['bun'] - fresh['median_ms']['native']
            results['apps'][name] = {'fresh': fresh, 'warm': steady, 'warm_block': blocked, 'live_pss_kib': mem,
                                     'prior_build_and_generation_ms': cost,
                                     'break_even_vs_bun': math.ceil(cost / gain) if gain > 0 else None}
            print(name, fresh['median_ms'], steady['median_ms'], flush=True)
    original = json.loads((p.HERE / 'direct/report.json').read_bytes())
    direct = p.BUILD / 'direct/resident-package/worker'
    if p.digest(direct.read_bytes()) != original['local']['pins']['main']:
        raise AssertionError('direct worker drift')
    commands = {k: [v, p.NODE / 'worker.js'] for k, v in hosts.items()}
    commands.update(manual=[p.NODE / 'build/node_pilot_rust_worker'], native=[direct])
    streams = regression_streams((p.NODE / 'results/workload.jsonl').read_bytes())
    for key, data in streams.items():
        expected = p.run(commands['node'], data)
        prior = original['qualification'][key]
        if p.digest(data) != prior['input'] or p.digest(expected) != prior['output']:
            raise AssertionError('reducer drift')
        for arm, cmd in commands.items():
            p.check(arm, p.run(cmd, data), expected)
        if key in ('saved', '40009'):
            measured = measure(commands, data, expected)
            results['reducer'][key] = measured
            print(key, measured['median_ms'], flush=True)
    results['qualification'] = original['qualification']
    save(OUT / 'hosts.json', results)


if __name__ == '__main__':
    main()
