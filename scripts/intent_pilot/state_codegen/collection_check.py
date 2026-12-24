"""Offline collection acquisition, parity, placement and cross-app reuse trials."""

import argparse
import json
import random
import shutil
import subprocess
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from time import perf_counter_ns

import pilot as p
from compare_hosts import measure
from shared import APPS, PACK, sample_pss
from specialized import save

ROOT = p.BUILD / 'collections'
OUT = p.HERE / 'collections'
HOST = '''
import readline from 'node:readline';
readline.createInterface({input:process.stdin}).on('line',line=>{
  process.stdout.write(JSON.stringify(step(JSON.parse(line)))+'\\n');
});
'''


def workload(seed, size=1024):
    rng = random.Random(seed)
    events = []
    for i in range(size * 3):
        if i < size or i % 4 in (0, 1):
            key = i if i < size else rng.randrange(size * 2)
            events.append([0, key, rng.randint(-10, 100), rng.sample(range(16), rng.randrange(1, 8))])
        elif i % 4 == 2:
            events.append([1, rng.randrange(size * 2)])
        else:
            events.append([2, rng.randrange(50), rng.randrange(16), rng.choice([8, 16, 32])])
    return ''.join(json.dumps(e, separators=(',', ':')) + '\n' for e in events).encode()


def lower(python, source, root):
    start = perf_counter_ns()
    graph = root / 'graph.json'
    save(graph, p.graph(python, source))
    meta = json.loads(p.run([p.GEN, graph, root / 'src', '--collection']))
    meta['acquire_ms'] = p.elapsed(start)
    return meta


def build(root, cache):
    start = perf_counter_ns()
    info = json.loads(p.run([PACK, root / 'src', cache]))
    info['ms'] = p.elapsed(start)
    binary = Path(info.pop('binary'))
    if p.digest(binary.read_bytes()) != info['pins']['main']:
        raise AssertionError('artifact drift')
    return info, binary


def exercise(python, bun, cache, name, index):
    folder = ROOT / name
    folder.mkdir(exist_ok=True)
    source = (APPS / f'{name}.js').read_text()
    (folder / 'app.mjs').write_text(source + HOST)
    with TemporaryDirectory(dir=folder) as tmp:
        work = Path(tmp)
        result = lower(python, source, work)
        cold, _ = build(work, cache)
        warm, _ = build(work, cache)
        if warm['rebuilt'] or cold['pins'] != warm['pins'] or (index and cold['rebuilt'] != ['main']):
            raise AssertionError('reuse')
        local, exe = build(work, ROOT / 'cache')
        shutil.copy2(exe, folder / 'worker')
        result.update(cold=cold, warm=warm, local=local)
    data = workload(3701 + index)
    (folder / 'events.jsonl').write_bytes(data)
    commands = {'node': ['node', folder / 'app.mjs'], 'bun': [bun, folder / 'app.mjs'], 'native': [folder / 'worker']}
    traces = []
    boundary = b'[0,3,5,[1,1]]\n[0,1,5,[1]]\n[2,5,1,2]\n[0,3,6,[]]\n[1,1]\n[2,-10,1,0]\n'
    for stream in [data, workload(9901 + index, 256), boundary]:
        ref = p.run(commands['node'], stream)
        for arm, command in commands.items():
            p.check(arm, p.run(command, stream), ref)
        traces.append({'input': p.digest(stream), 'output': p.digest(ref), 'lines': len(ref.splitlines())})
    result['traces'] = traces
    ref = p.run(commands['node'], data)
    result['timing'] = measure(commands, data, ref)
    partial = b''.join(data.splitlines(keepends=True)[:1024])
    response = b''.join(ref.splitlines(keepends=True)[:1024])
    result['pss'] = {arm: [sample_pss(cmd, partial, response) for _ in range(3)] for arm, cmd in commands.items()}
    result['bytes'] = [len(data), len(ref)]
    return result


def negatives(python, bun):
    source = (APPS / 'queue.js').read_text()
    rejected = []
    with TemporaryDirectory(dir=ROOT) as tmp:
        folder = Path(tmp)
        for old, new in [('>=', '>'), ('a.id - b.id', 'b.id - a.id'), ('row.meta.tags.includes', 'row.meta.score.includes'),
                         (' * 2', ' * 1001'), ('slice(0', 'slice(1'), ('event[1], meta', 'event[2], meta'),
                         ('rows.delete', 'rows.has'), ('row.id, row.meta', 'row.id,, row.meta'),
                         ('row.meta.score >=', 'event[2] >='), ('tags: event[3]', 'tags: event[2]')]:
            changed = source.replace(old, new)
            graph = folder / 'input.json'
            save(graph, p.graph(python, changed))
            result = subprocess.run([p.GEN, graph, folder / 'denied', '--collection'], capture_output=True, check=False, timeout=10)
            if result.returncode != 1 or (folder / 'denied').exists():
                raise AssertionError((old, result.stderr))
            rejected.append({'edit': [old, new], 'reason': result.stderr.decode().strip()})
            if old == '>=':
                host = folder / 'fallback.mjs'
                host.write_text(changed + HOST)
                for engine in ['node', bun]:
                    p.check('unsupported predicate', p.run([engine, host], b'[0,1,5,[0]]\n[2,5,0,1]\n'), b'1\n[]\n')
        meta = lower(python, source.replace(' * 2', ' * 7'), folder)
        edit, binary = build(folder, ROOT / 'cache')
        if not {'kernel_store', 'kernel_view'} <= set(edit['reused']):
            raise AssertionError('library drift')
        p.check('changed factor', p.run([binary], b'[0,1,5,[0]]\n[2,5,0,1]\n'), b'1\n[[1,35,1]]\n')
    invalid = [b'[0,1,1,[1001]]', b'[0,1,1.5,[]]', b'[2,5,1,257]', b'[1,-1]', b'[5,1]', b' ' * 513]
    for event in invalid:
        r = subprocess.run([ROOT / 'queue/worker'], input=event + b'\n', capture_output=True, check=False, timeout=5)
        if not r.returncode or r.stdout:
            raise AssertionError('input domain')
    return {'rejected': rejected, 'aborts': len(invalid), 'edit': meta, 'build': edit}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--python', required=True, type=Path)
    cli.add_argument('--bun', default='bun')
    args = cli.parse_args()
    python = args.python.absolute()
    ROOT.mkdir(exist_ok=True, parents=True)
    OUT.mkdir(exist_ok=True)
    p.run(['cargo', 'build', '--offline', '--release', '--bin', 'functions', '--bin', 'state_codegen'])
    with TemporaryDirectory(dir=ROOT) as tmp:
        report = {name: exercise(python, args.bun, Path(tmp), name, i) for i, name in enumerate(['queue', 'products'])}
    for name, row in report.items():
        print(name, row['timing']['median_ms'], {a: median(v) for a, v in row['pss'].items()})
    report['controls'] = negatives(python, args.bun)
    report['versions'] = {host: p.run([cmd, '--version']).decode().strip() for host, cmd in [('node', 'node'), ('bun', args.bun)]}
    save(OUT / 'report.json', report)


if __name__ == '__main__':
    main()
