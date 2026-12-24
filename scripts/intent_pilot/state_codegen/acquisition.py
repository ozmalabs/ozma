"""Replay measured application packages against the resident catalog and execution gate."""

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
from collection_check import APPS, HOST, OUT, ROOT
from shared import NODE
from specialized import save


def read(path):
    return json.loads(path.read_bytes())


def index(cases):
    records = {}
    with subprocess.Popen([p.GEN.with_name('catalog')], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        def request(label, **options):
            start = perf_counter_ns()
            proc.stdin.write(json.dumps(options).encode() + b'\n')
            proc.stdin.flush()
            reply = json.loads(proc.stdout.readline())
            reply['roundtrip_ms'] = p.elapsed(start)
            records[label] = reply
            if reply['ok'] != (label != 'cycle'):
                raise AssertionError((label, reply))
            return reply

        def install(label, name, catalog):
            entries = {key: {'sha256': pin, 'requires': catalog['dependencies'][key]}
                       for key, pin in catalog['sources'].items()}
            return request(label, op='install', app=name, components=entries)

        arithmetic = read(p.HERE / 'shared/report.json')
        for name in ['meter', 'inventory', 'tracker', 'invoice']:
            install(name, name, arithmetic[name]['plain']['catalog'])
        direct = read(p.HERE / 'direct/report.json')['sources']
        install('reducer', 'reducer', {'sources': {k[:-3]: v for k, v in direct.items()},
                                      'dependencies': {'main': ['kernel_key', 'kernel_checksum'],
                                                       'kernel_key': [], 'kernel_checksum': []}})
        for name in ['queue', 'products']:
            install(name, name, cases[name]['catalog'])
        if set(records['products']['reused']) != {'kernel_store', 'kernel_view'}:
            raise AssertionError('collection reuse')
        edit = install('factor', 'queue', cases['controls']['edit']['catalog'])
        if edit['invalidated'] != ['main']:
            raise AssertionError('factor invalidation')
        change = json.loads(json.dumps(cases['queue']['catalog']))
        change['sources']['kernel_view'] = p.digest(b'changed view')
        changed = install('view', 'queue', change)
        if set(changed['invalidated']) != {'main', 'kernel_view'}:
            raise AssertionError('dependent invalidation')
        request('cycle', op='install', app='queue', components={'a': {'sha256': '1' * 64, 'requires': ['a']}})
        for name, prior in [('queue', changed), ('products', records['products'])]:
            if request(name + '_lookup', op='lookup', app=name)['identities'] != prior['identities']:
                raise AssertionError('non-atomic index')
        install('restore', 'queue', cases['queue']['catalog'])
        proc.communicate(timeout=5)
        if proc.returncode:
            raise AssertionError('catalog exit')
    return records


def experiment(folder, name, source, worker, data, commands, timing, memory, compile_ms):
    folder.mkdir()
    domain = name + '/1'
    shutil.copy2(source, folder / 'app.js')
    shutil.copy2(worker, folder / 'worker')
    expected = p.run(commands['node'], data)
    p.check('Bun', p.run(commands['bun'], data), expected)
    p.check('Rust', p.run([worker] + (['--batch'] if name == 'arithmetic' else []), data), expected)
    if timing['input'] != p.digest(data) or timing['stdout'] != p.digest(expected):
        raise AssertionError('trace drift')
    pins = {key: p.digest((folder / key).read_bytes()) for key in ['app.js', 'worker']}
    proof = {'domain': domain, 'source_sha256': pins['app.js'], 'worker_sha256': pins['worker'],
             'traces': [{'input': p.digest(data), 'output': p.digest(expected)}]}
    save(folder / 'qualification.json', proof)
    pins['qualification.json'] = p.digest((folder / 'qualification.json').read_bytes())
    costs = {arm: {'us': round(timing['median_ms'][arm] * 1000), 'kib': round(median(memory[arm]))}
             for arm in ['node', 'bun', 'native']}
    save(folder / 'manifest.json', {'schema': 'ozma.execution/1', 'domain': domain, 'pins': pins, 'costs': costs})
    reviewed = p.digest((folder / 'manifest.json').read_bytes())
    report = {'costs': costs, 'manifest': reviewed}

    def choose(label, **changes):
        query = {'domain': domain, 'enabled': True, 'hosts': ['node', 'bun'], 'input': data.decode(),
                 'retained': False, 'bridge_us': 0, 'sessions': 1, 'compile_us': 0, **changes}
        start = perf_counter_ns()
        reply = json.loads(p.run([p.GEN.with_name('place'), folder, reviewed], json.dumps(query).encode()))
        selected = reply['selected']
        if selected == 'native':
            output = reply.pop('stdout').encode()
        else:
            if selected not in query['hosts']:
                raise AssertionError(reply)
            output = p.run(commands[selected], data)
        reply['end_to_end_ms'] = p.elapsed(start)
        p.check(label, output, expected)
        report[label] = reply
        return selected

    if choose('warm') != 'native' or choose('cold', compile_us=round(compile_ms * 1000)) != 'bun':
        raise AssertionError(report)
    if choose('amortized', compile_us=round(compile_ms * 1000), sessions=1000) != 'native':
        raise AssertionError(report)
    if choose('disabled', enabled=False, hosts=['node']) != 'node' or choose('bridge', bridge_us=1000000) != 'bun':
        raise AssertionError(report)
    choose('retained', retained=True, bridge_us=5000)
    (folder / 'worker').write_bytes(b'corrupt')
    if choose('drift') == 'native':
        raise AssertionError('changed binary')
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bun', default='bun')
    args = parser.parse_args()
    p.run(['cargo', 'build', '--offline', '--release', '--bin', 'catalog', '--bin', 'place'])
    cases = read(OUT / 'report.json')
    hosts = read(p.HERE / 'shared/hosts.json')
    results = {'catalog': index(cases), 'ui': json.loads(p.run([p.GEN.with_name('place'), '--compare-ui'],
                                                              (OUT / 'mixed.json').read_bytes()))}
    with TemporaryDirectory(dir=ROOT) as tmp:
        root = Path(tmp)
        engines = {'node': 'node', 'bun': args.bun}
        rng = random.Random(8732)
        events = ''.join(f'[{rng.randrange(1, 20)},{rng.randrange(1, 9)}]\n' for _ in range(4000)).encode()
        (root / 'app.mjs').write_text((APPS / 'meter.js').read_text() + '\nexport {step};')
        (root / 'reference.mjs').write_text(NODE)
        meter = hosts['apps']['meter']
        results['arithmetic'] = experiment(root / 'arithmetic', 'arithmetic', APPS / 'meter.js', p.BUILD / 'shared/meter',
                                           events, {k: [v, root / 'reference.mjs'] for k, v in engines.items()},
                                           meter['fresh'], meter['live_pss_kib'], meter['prior_build_and_generation_ms'])
        data = (p.NODE / 'results/workload.jsonl').read_bytes()
        direct = read(p.HERE / 'direct/report.json')
        worker = p.BUILD / 'direct/resident-package/worker'
        commands = {k: [v, p.NODE / 'worker.js'] for k, v in engines.items()}
        expected = p.run(commands['node'], data)
        mem = {k: [p.pss(cmd, data, expected)] for k, cmd in {**commands, 'native': [worker]}.items()}
        results['reducer'] = experiment(root / 'reducer', 'reducer', p.SOURCE, worker, data, commands,
                                        hosts['reducer']['saved'], mem, direct['builds']['cold']['ms'])
        case = cases['queue']
        js = ROOT / 'queue/app.mjs'
        if js.read_text() != (APPS / 'queue.js').read_text() + HOST:
            raise AssertionError('stale JS')
        results['collection'] = experiment(root / 'collection', 'collection', APPS / 'queue.js', ROOT / 'queue/worker',
                                           (ROOT / 'queue/events.jsonl').read_bytes(), {k: [v, js] for k, v in engines.items()},
                                           case['timing'], case['pss'], case['cold']['ms'] + case['acquire_ms'])
    save(OUT / 'acquisition.json', results)
    print('verified', list(results))


if __name__ == '__main__':
    main()
