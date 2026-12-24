"""L1–L5 offline direct lowering, cache invalidation, and session comparison."""

import argparse
import json
import shutil
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory
from time import perf_counter_ns

import persistence
import pilot as p
import specialized as k

ROOT = p.BUILD / 'direct'
RESULTS = p.HERE / 'direct'
BUILDER = p.GEN.with_name('functions')


def generate(python, source, label):
    path = ROOT / f'{label}.json'
    path.write_bytes(json.dumps(p.graph(python, source), separators=(',', ':')).encode())
    folder = ROOT / label
    meta = json.loads(p.run([p.GEN, path, folder, '--direct']))
    if meta['sources'] != {f.name: p.digest(f.read_bytes()) for f in folder.glob('*.rs')}:
        raise AssertionError('stale source')
    return folder, meta


def trial(cache, folder, expected):
    start = perf_counter_ns()
    info = json.loads(p.run([BUILDER, folder, cache]))
    info['ms'] = p.elapsed(start)
    binary = Path(info.pop('binary'))
    if set(info['rebuilt']) != set(expected) or p.digest(binary.read_bytes()) != info['pins']['main']:
        raise AssertionError(info)
    return info, binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--python', required=True, type=Path)
    python = parser.parse_args().python.absolute()
    ROOT.mkdir(exist_ok=True, parents=True)
    RESULTS.mkdir(exist_ok=True)
    p.run(['cargo', 'build', '--release', '--offline', '--quiet'])
    source = p.SOURCE.read_text()
    base, meta = generate(python, source, 'base')
    if generate(python, source, 'repeat')[1] != meta:
        raise AssertionError('unstable direct generation')
    saved = (p.NODE / 'results/workload.jsonl').read_bytes()
    node = ['node', p.NODE / 'worker.js']
    reference = p.run(node, saved)
    builds = {}
    with TemporaryDirectory(dir=ROOT) as temp:
        cache = Path(temp)
        builds['cold'], binary = trial(cache, base, ['kernel_checksum', 'kernel_key', 'main'])
        p.check('cold', p.run([binary], saved), reference)
        builds['warm'], _ = trial(cache, base, [])
        for label, old, new, rebuild in [('prime', '0x100000001b3n', '0x100000001b5n', ['kernel_checksum', 'main']),
                                          ('reply', "errorReply('bad_key')", "errorReply('invalid_key')", ['main'])]:
            variant = source.replace(old, new)
            folder, _ = generate(python, variant, label)
            builds[label], candidate = trial(cache, folder, rebuild)
            shutil.copyfile(p.NODE / 'worker.js', cache / 'worker.js')
            (cache / 'reducer.js').write_text(variant)
            expected = p.run(['node', cache / 'worker.js'], saved)
            if expected == reference:
                raise AssertionError('inert edit')
            p.check(label, p.run([candidate], saved), expected)
            builds[label]['stdout'] = p.digest(expected)
        builds['restore'], binary = trial(cache, base, [])
        if builds['restore']['pins'] != builds['cold']['pins']:
            raise AssertionError('unstable cache identity')
        binary.write_bytes(b'corrupt')
        builds['repair'], binary = trial(cache, base, ['main'])
        p.check('repair', p.run([binary], saved), reference)
        key_lib, = cache.glob('functions/kernels/kernel_key/*/libkernel_key.rlib')
        key_lib.write_bytes(b'corrupt')
        builds['kernel_repair'], binary = trial(cache, base, ['kernel_key', 'main'])
        p.check('kernel repair', p.run([binary], saved), reference)
        rejected = []
        for old, new in [('keys.sort();', ''), ('current.version + 1', 'current.version + 2'),
                         ('hash * prime', 'hash + prime'), ('!isSafeInteger(value)', '!isSafeInteger(seq)'),
                         ("op === 'snapshot'", "op === 'snap'")]:
            graph = cache / 'negative.json'
            k.save(graph, p.graph(python, source.replace(old, new)))
            dest = cache / 'denied'
            result = subprocess.run([p.GEN, graph, dest, '--direct'], capture_output=True, timeout=10, check=False)
            if result.returncode != 1 or dest.exists():
                raise AssertionError(old)
            rejected.append({'edit': [old, new], 'reason': result.stderr.decode().strip()})
    stable = json.loads(p.run([BUILDER, base, ROOT / 'cache']))
    direct = Path(stable.pop('binary'))
    if p.digest(direct.read_bytes()) != stable['pins']['main']:
        raise AssertionError('binary drift')
    typed = Path(k.build(p.HERE / 'specialized/typed.rs', ROOT / 'typed-cache')['binary'])
    commands = {'node': node, 'manual': [p.NODE / 'build/node_pilot_rust_worker'], 'typed': [typed], 'direct': [direct]}
    streams = k.regression_streams(saved)
    expected = {name: p.run(node, data) for name, data in streams.items()}
    old = json.loads((p.HERE / 'specialized/qualification.json').read_text())
    for name, data in streams.items():
        for arm, cmd in commands.items():
            p.check(arm, p.run(cmd, data), expected[name])
        if old[name] != {'lines': len(expected[name].splitlines()), 'input': p.digest(data), 'output': p.digest(expected[name])}:
            raise AssertionError('regression trace drift')
    controls = []
    for name, data in k.negative_cases():
        if len(data) <= 131072 and all(len(line) <= 4096 for line in data.splitlines()):
            p.check(name, p.run([direct], data), p.run(node, data))
            controls.append(name)
    # Even a caller that keeps sending commands cannot start a 65th session.
    shutdown = b'{"op":"shutdown"}\n'
    persistent = [direct, '--persistent']
    p.check('session limit', p.run(persistent, shutdown * 65), p.run(node, shutdown) * 64)
    for data in [b' ' * 4097 + b'\n', b'{}\n' * 4097, (b' ' * 4095 + b'\n') * 33]:
        result = subprocess.run(persistent, input=data, capture_output=True, timeout=10, check=False)
        if result.returncode == 0 or result.stdout.count(b'"type":"ready"') != 1:
            raise AssertionError('budget overrun')
    bench = {'saved': saved, 'unseen': streams['40009']}
    timings = {name: k.measure(commands, data) for name, data in bench.items()}
    sessions = persistence.measure(direct, bench, {'saved': reference, 'unseen': expected['40009']})
    sessions.pop('binary')
    for file in base.glob('*.rs'):
        shutil.copy2(file, RESULTS / file.name)
    k.save(RESULTS / 'report.json', {'timings': timings, 'sessions': sessions, 'builds': builds, 'local': stable,
                                   'qualification': old, 'rejected': rejected, 'graph': meta['graph_sha256'],
                                   'sources': meta['sources'], 'generator': p.digest(p.GEN.read_bytes()),
                                   'builder': p.digest(BUILDER.read_bytes()), 'controls': controls,
                                   'session_limit': 64, 'budget_aborts': 3})
    print([v['median_ms'] for v in timings.values()])


if __name__ == '__main__':
    main()
