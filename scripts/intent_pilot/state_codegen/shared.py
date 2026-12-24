"""Local graph, compiler and execution experiments for independent JS modules."""

import argparse
import json
import math
import random
import selectors
import shutil
import subprocess
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from time import perf_counter_ns

import pilot as p
from specialized import save

APPS = p.HERE / 'apps'
OUT = p.HERE / 'shared'
ROOT = p.BUILD / 'shared'
PACK = p.GEN.with_name('functions')
NODE = '''import {step} from './app.mjs';
import fs from 'node:fs';
const lines=fs.readFileSync(0,'utf8').trimEnd().split('\\n');
let output='';
for(const line of lines) output+=JSON.stringify(step(...JSON.parse(line)))+'\\n';
process.stdout.write(output);
'''


def variants(source, tools):
    yield 'plain', source
    module = (source + '\nexport {step};').encode()
    yield 'renamed', source.replace('step(', 'entry(') + '\nexport {entry as step};'
    yield 'minified', p.run([tools / 'esbuild', '--bundle', '--minify', '--format=esm'], module).decode()
    yield 'rollup', p.run([tools / 'rollup', '--format', 'es', '--silent'], module).decode()
    with TemporaryDirectory(dir=ROOT) as tmp:
        entry = Path(tmp) / 'entry.js'
        helper = next(line for line in source.splitlines() if line.startswith('function '))
        name = helper.split('(')[0].split()[1]
        entry.with_name('helper.js').write_text('export ' + helper)
        entry.write_text(source.replace(helper, f"import {{{name}}} from './helper.js';") + '\nexport {step};')
        yield 'split_bundle', p.run([tools / 'esbuild', entry, '--bundle', '--minify', '--format=esm']).decode()


def sample_pss(cmd, data, expected):
    # Pause after identical work while the process awaits the next command.
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        try:
            proc.stdin.write(data)
            proc.stdin.flush()
            output = bytearray()
            with selectors.DefaultSelector() as selector:
                selector.register(proc.stdout, selectors.EVENT_READ)
                while len(output) < len(expected):
                    if not selector.select(timeout=5):
                        raise TimeoutError('live response')
                    chunk = proc.stdout.read1(4096)
                    if not chunk:
                        break
                    output.extend(chunk)
            if output != expected:
                raise AssertionError('live trace')
            mem = Path(f'/proc/{proc.pid}/smaps_rollup').read_text()
            return next(int(s.split()[1]) for s in mem.splitlines() if s.startswith('Pss:'))
        finally:
            proc.kill()


def benchmark(folder, binary, data, expected, build_ms):
    commands = {'node': ['node', folder / 'reference.mjs'], 'native': [binary, '--batch']}
    timings = {'node': [], 'native': []}
    for i in range(10):
        for arm in list(commands)[::(-1 if i % 2 else 1)]:
            start = perf_counter_ns()
            actual = p.run(commands[arm], data)
            timings[arm].append(p.elapsed(start))
            p.check(arm, actual, expected)
    ms = {arm: median(values) for arm, values in timings.items()}
    gain = ms['node'] - ms['native']
    (folder / 'live.mjs').write_text("""import {step} from './app.mjs';
import readline from 'node:readline';
readline.createInterface({input:process.stdin}).on('line',l=>process.stdout.write(JSON.stringify(step(...JSON.parse(l)))+'\\n'));
""")
    live = {'node': ['node', folder / 'live.mjs'], 'native': [binary]}
    prefix = b''.join(data.splitlines(keepends=True)[:128])
    output = b''.join(expected.splitlines(keepends=True)[:128])
    pss = {arm: [sample_pss(cmd, prefix, output) for _ in range(3)] for arm, cmd in live.items()}
    return {'ms': ms, 'samples_ms': timings, 'live_pss_kib': pss,
            'break_even_sessions': math.ceil(build_ms / gain) if gain > 0 else None}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--python', type=Path, required=True)
    cli.add_argument('--tools', type=Path, default=Path('ozagia/web/node_modules/.bin'))
    args = cli.parse_args()
    python = args.python.absolute()
    p.run(['cargo', 'build', '--release', '--quiet', '--offline'])
    OUT.mkdir(exist_ok=True)
    ROOT.mkdir(exist_ok=True, parents=True)
    report = {'local_catalog': {}}
    with TemporaryDirectory(dir=ROOT) as d:
        root = Path(d)
        cache = root / 'cache'
        shared = None
        for index, name in enumerate(['meter', 'inventory', 'tracker', 'invoice']):
            rng = random.Random(8732 + index)
            data = ''.join(f'[{rng.randrange(1, 20)},{rng.randrange(1, 9)}]\n' for _ in range(4000)).encode()
            source = (APPS / f'{name}.js').read_text()
            results = {}
            for label, js in variants(source, args.tools.absolute()):
                folder = root / f'{name}-{label}'
                graph = root / 'graph.json'
                started = perf_counter_ns()
                save(graph, p.graph(python, js))
                meta = json.loads(p.run([p.GEN, graph, folder, '--shared']))
                generated = p.elapsed(started)
                start = perf_counter_ns()
                build = json.loads(p.run([PACK, folder, cache]))
                cost = p.elapsed(start)
                binary = Path(build.pop('binary'))
                if p.digest(binary.read_bytes()) != build['pins']['main']:
                    raise AssertionError('binary drift')
                (folder / 'app.mjs').write_text(js + ('\nexport {step};' if label == 'plain' else ''))
                (folder / 'reference.mjs').write_text(NODE)
                expected = p.run(['node', folder / 'reference.mjs'], data)
                p.check(label, p.run([binary, '--batch'], data), expected)
                if label == 'plain':
                    baseline = expected
                    pins = build['pins']
                    if index == 0:
                        shared, = set(pins) - {'main'}
                    elif shared not in build['reused'] or pins[shared] != report['meter']['plain']['build']['pins'][shared]:
                        raise AssertionError('cross-application reuse lost')
                    if len(meta['catalog']['states']) != [1, 2, 3, 2][index]:
                        raise AssertionError('state inference')
                    results['measure'] = benchmark(folder, binary, data, expected, cost + generated)
                    local = json.loads(p.run([PACK, folder, ROOT / 'catalog']))
                    exe = Path(local.pop('binary'))
                    if p.digest(exe.read_bytes()) != local['pins']['main']:
                        raise AssertionError('persistent catalog drift')
                    p.check('persistent catalog', p.run([exe, '--batch'], data), expected)
                    shutil.copy2(exe, ROOT / name)
                    report['local_catalog'][name] = local
                elif expected != baseline or build['rebuilt'] or pins != build['pins']:
                    raise AssertionError((name, label, build))
                results[label] = {'build': build, 'generate_ms': generated, 'build_ms': cost,
                                  'source': p.digest(js.encode()), 'input': p.digest(data),
                                  'stdout': p.digest(expected), **meta}
            report[name] = results
        source = (APPS / 'inventory.js').read_text()
        changed = source.replace('boxes * size', 'boxes - size')
        save(graph, p.graph(python, changed))
        folder = root / 'edited'
        edit = json.loads(p.run([p.GEN, graph, folder, '--shared']))
        info = json.loads(p.run([PACK, folder, cache]))
        binary = info.pop('binary')
        if len(info['rebuilt']) != 3 or info['reused']:
            raise AssertionError('stale transitive dependency')
        (folder / 'app.mjs').write_text(changed + '\nexport {step};')
        (folder / 'reference.mjs').write_text(NODE)
        reply = p.run(['node', folder / 'reference.mjs'], data)
        p.check('edit', p.run([binary, '--batch'], data), reply)
        report['edit'] = {'build': info, 'stdout': p.digest(reply), **edit}
        report['drift'] = {}
        for file in [folder / 'main.rs', *sorted(folder.glob('kernel_*.rs'))]:
            original = file.read_bytes()
            file.write_bytes(original + b' ')
            proc = subprocess.run([PACK, folder, cache], capture_output=True, timeout=10, check=False)
            file.write_bytes(original)
            if proc.returncode != 1 or proc.stdout:
                raise AssertionError('source drift accepted')
            report['drift'][file.name] = proc.stderr.decode().strip()
        rejected = []
        for old, new in [('boxes * size', 'boxes / size'), ('boxes * size', 'units(boxes,size)'),
                         ('boxes * size', 'stock * size'), ('boxes * size', 'missing(boxes,size)'),
                         ('500123', '9007199254740992'), ('stock = stock', 'other = stock')]:
            save(graph, p.graph(python, source.replace(old, new)))
            proc = subprocess.run([p.GEN, graph, root / 'bad', '--shared'], capture_output=True, timeout=10, check=False)
            if proc.returncode != 1 or (root / 'bad').exists():
                raise AssertionError(new)
            rejected.append([new, proc.stderr.decode().strip()])
        report['rejected'] = rejected
        # An unsupported but executable JS operator remains with Node. No
        # attempt is made to replay a partially executed native request.
        fallback = source.replace('boxes * size', 'boxes / size')
        (folder / 'app.mjs').write_text(fallback + '\nexport {step};')
        output = p.run(['node', folder / 'reference.mjs'], b'[12,3]\n[18,6]\n')
        p.check('division fallback', output, b'500117\n500112\n')
        report['fallback'] = {'host': 'node', 'output': output.decode()}
        for payload in [b'[9007199254740992,1]\n', b'[9007199254740991,2]\n', b'[1,2]\n[1.5,2]\n',
                        b'[9007199254740991,1]\n[1,1]\n']:
            proc = subprocess.run([ROOT / 'meter', '--batch'], input=payload, capture_output=True, check=False, timeout=10)
            if not proc.returncode or proc.stdout:
                raise AssertionError('unsafe batch')
        report['aborted_batches'] = 4
    save(OUT / 'report.json', report)
    print({name: report[name]['measure']['ms'] for name in report['local_catalog']})


if __name__ == '__main__':
    main()
