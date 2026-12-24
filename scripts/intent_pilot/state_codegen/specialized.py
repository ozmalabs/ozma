"""Offline differential qualification of the typed graph build and resident opt-in."""

import argparse
import json
import shutil
import subprocess
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from time import perf_counter_ns

import pilot as p
from contract_probe import FULL_EXAMPLE, generate_workload, negative_cases
from resident_check import run as session
from resident_check import send, start

ROOT = p.HERE / 'build/typed'
RESULTS = p.HERE / 'specialized'
PACKER = p.GEN.with_name('subpacks')


def save(path, data):
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + '\n')


def lower(python, source, name, typed=True):
    graph = p.graph(python, source)
    input_path = ROOT / f'{name}.json'
    input_path.write_bytes(json.dumps(graph, separators=(',', ':')).encode())
    path = ROOT / f'{name}.rs'
    evidence = json.loads(p.run([p.GEN, input_path, path, *(['--typed'] if typed else [])]))
    if p.digest(path.read_bytes()) != evidence['rust_sha256']:
        raise AssertionError('stale generated code')
    return path, evidence


def build(path, cache):
    before = perf_counter_ns()
    outcome = json.loads(p.run([PACKER, path, cache]))
    outcome['wall_ms'] = p.elapsed(before)
    outcome['executable_sha256'] = p.digest(Path(outcome['binary']).read_bytes())
    return outcome


def measure(commands, payload):
    reference = p.run(commands['node'], payload)
    rows = []
    names = list(commands)
    for reverse in (False, True):
        order = names[::-1] if reverse else names
        for offset in range(len(order)):
            row = {}
            for name in order[offset:] + order[:offset]:
                before = perf_counter_ns()
                output = p.run(commands[name], payload)
                row[name] = p.elapsed(before)
                p.check(name, output, reference)
            rows.append(row)
    samples = {key: [p.pss(cmd, payload, reference) for _ in range(3)] for key, cmd in commands.items()}
    return {'runs_ms': rows, 'median_ms': {name: median(row[name] for row in rows) for name in names},
            'pss_kib': samples, 'median_kib': {name: median(s) for name, s in samples.items()}}


def ready(command):
    before = perf_counter_ns()
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        if json.loads(proc.stdout.readline()) != {'ok': True, 'type': 'ready', 'protocol': 1}:
            raise AssertionError('startup frame')
        duration = p.elapsed(before)
        proc.communicate(b'{"op":"shutdown"}\n', timeout=5)
    return duration


def resident(host, python, package, pin, data, new):
    with TemporaryDirectory() as d:
        folder = Path(d)
        snapshot = folder / 'package'
        shutil.copytree(package, snapshot)
        base = [host, p.PILOT, python, folder / 'cache.json']
        cmd = [*base, '--candidate', snapshot, pin]
        ref = p.run(['node', p.NODE / 'worker.js'], data)
        report = {}
        with start(base) as child:
            default = session(child, data, ref)
            if default['implementation'] != 'manual':
                raise AssertionError(default)
        with start(cmd) as child:
            for label, stream in [('exact', data), ('unseen', new)]:
                reference = p.run(['node', p.NODE / 'worker.js'], stream)
                reply = session(child, stream, reference)
                if reply.get('implementation') != 'specialized':
                    raise AssertionError(reply)
                report[label] = reply
                samples = []
                direct_samples = []
                for _ in range(7):
                    before = perf_counter_ns()
                    session(child, stream, reference)
                    samples.append(p.elapsed(before))
                    before = perf_counter_ns()
                    p.check('resident comparison', p.run(['node', p.NODE / 'worker.js'], stream), reference)
                    direct_samples.append(p.elapsed(before))
                report[label]['warm_ms'] = samples
                report[label]['direct_ms'] = direct_samples
                mem = Path(f'/proc/{child.pid}/smaps_rollup').read_text()
                report[label]['host_idle_pss_kib'] = next(int(s.split()[1]) for s in mem.splitlines() if s.startswith('Pss:'))
            for label, flags in [('retained', {'retained': True}), ('disabled', {'enabled': False}),
                                 ('bridge', {'bridge_us': 1_000_000})]:
                report[label] = session(child, data, ref, 'engine', **flags)['reason']
            outside = b'{"op":"unknown"}\n{"op":"shutdown"}\n'
            report['outside'] = session(child, outside, p.run(['node', p.NODE / 'worker.js'], outside), 'engine')['reason']
            report['negative_controls'] = {}
            for label, stream in negative_cases():
                if len(stream) <= 131072:
                    reference = p.run(['node', p.NODE / 'worker.js'], stream)
                    result = session(child, stream, reference, 'engine')
                    report['negative_controls'][label] = result['reason']
                else:
                    result = send(child, {'input': stream.decode(), 'retained': False, 'enabled': True})
                    if result.get('mode') != 'abort' or result.get('error') != 'stream budget':
                        raise AssertionError(result)
                    report['negative_controls'][label] = result['error']
            for name in ('typed_runtime.rs', 'inference.json', 'worker', 'manifest.json', 'build.json'):
                path = snapshot / name
                original = path.read_bytes()
                path.write_bytes(original + b' ')
                report[name] = session(child, data, ref, 'engine')['reason']
                path.write_bytes(original)
            session(child, data, ref)
        with start([*cmd[:-1], '0' * 64]) as child:
            report['wrong_pin'] = session(child, data, ref, 'engine')['reason']
        manifest = json.loads((snapshot / 'manifest.json').read_bytes())
        manifest['qualified'] = False
        save(snapshot / 'manifest.json', manifest)
        new_pin = p.digest((snapshot / 'manifest.json').read_bytes())
        with start([*cmd[:-1], new_pin]) as child:
            report['unqualified'] = session(child, data, ref, 'engine')['reason']
        # Explicitly trust a failing test executable in this disposable copy
        # to exercise the post-launch abort path independently of drift checks.
        manifest['qualified'] = True
        shutil.copy2('/bin/false', snapshot / 'worker')
        failed_pin = p.digest((snapshot / 'worker').read_bytes())
        build_record = json.loads((snapshot / 'build.json').read_bytes())
        build_record['persistent']['executable_sha256'] = failed_pin
        build_record['persistent']['pins']['application_artifact'] = failed_pin
        save(snapshot / 'build.json', build_record)
        for name in ['build.json', 'worker']:
            manifest['pins'][name] = p.digest((snapshot / name).read_bytes())
        save(snapshot / 'manifest.json', manifest)
        with start([*cmd[:-1], p.digest((snapshot / 'manifest.json').read_bytes())]) as child:
            result = send(child, {'input': new.decode(), 'retained': False, 'enabled': True})
            if result != {'mode': 'abort', 'error': 'child failed; no replay'}:
                raise AssertionError('post-launch replay')
            report['post_launch'] = result
        return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--python', type=Path, required=True)
    parser.add_argument('--host', type=Path, required=True)
    args = parser.parse_args()
    python = args.python.absolute()
    ROOT.mkdir(exist_ok=True, parents=True)
    RESULTS.mkdir(exist_ok=True)
    p.run(['cargo', 'build', '--offline', '--release', '--quiet'])
    source = p.SOURCE.read_text()
    generic, _ = lower(python, source, 'generic', False)
    typed, meta = lower(python, source, 'typed')
    repeat, second = lower(python, source, 'repeat')
    if repeat.read_bytes() != typed.read_bytes() or second != meta:
        raise AssertionError('unstable specialization')
    if 'checked UTF-16 recurrence' not in typed.read_text() or len(meta['inference']['increments']) != 2:
        raise AssertionError('missing arithmetic specialization')
    if typed.read_text().count(',typed_row(') != 2:
        raise AssertionError('typed rows missing')
    if typed.read_text().count('increment outside inferred range') != 2:
        raise AssertionError('increment lowering missing')
    negatives = []
    for old, new in [('keys.sort();', ''), ('current.version + 1', 'current.version / 2'),
                     ('state.seq = seq;', 'fetch(seq);'), ('keys.sort()', 'keys.reverse()'),
                     ('return hex;', 'return checksumOf(rows);'), ('version: 1 });', 'other: 1 });'),
                     ('current === undefined', 'current !== undefined'),
                     ('!isSafeInteger(value)', '!isSafeInteger(seq)')]:
        changed_source = source.replace(old, new)
        if changed_source == source:
            raise AssertionError('stale negative control')
        g = p.graph(python, changed_source)
        path = ROOT / 'negative.json'
        save(path, g)
        denied = ROOT / 'denied.rs'
        denied.unlink(missing_ok=True)
        proc = subprocess.run([p.GEN, path, denied, '--typed'], check=False, capture_output=True, timeout=10)
        if proc.returncode != 1 or denied.exists():
            raise AssertionError((old, new, proc.returncode))
        negatives.append({'edit': [old, new], 'reason': proc.stderr.decode().strip()})
    broken = json.loads((ROOT / 'typed.json').read_bytes())
    broken['edges'].remove(next(e for e in broken['edges'] if e['type'] == 'binds_to'))
    save(path, broken)
    proc = subprocess.run([p.GEN, path, denied, '--typed'], check=False, capture_output=True, timeout=10)
    if proc.returncode != 1 or denied.exists():
        raise AssertionError('broken binding accepted')
    negatives.append({'edit': 'missing binding', 'reason': proc.stderr.decode().strip()})
    saved = (p.NODE / 'results/workload.jsonl').read_bytes()
    changed = source.replace("errorReply('bad_key')", "errorReply('invalid_key')")
    edited, _ = lower(python, changed, 'edited')
    # The specialization must respect both changing constants and a changed
    # operation. Masked addition is outside the fused multiply recurrence.
    prime, _ = lower(python, source.replace('0x100000001b3n', '0x100000001b5n'), 'prime')
    if 'checked UTF-16 recurrence' not in prime.read_text() or prime.read_bytes() == typed.read_bytes():
        raise AssertionError('ignored multiplier edit')
    addition, _ = lower(python, source.replace('hash * prime', 'hash + prime'), 'addition')
    if 'checked UTF-16 recurrence' in addition.read_text():
        raise AssertionError('incorrect recurrence match')
    version_source = source.replace('current.version + 1', 'current.version + 2')
    version_graph = ROOT / 'version.json'
    save(version_graph, p.graph(python, version_source))
    version = ROOT / 'version.rs'
    version.unlink(missing_ok=True)
    result = subprocess.run([p.GEN, version_graph, version, '--typed'], capture_output=True, check=False)
    if result.returncode == 1 and not version.exists():
        negatives.append({'edit': 'version + 2', 'reason': result.stderr.decode().strip()})
        version, _ = lower(python, version_source, 'version_generic', False)
    else:
        result.check_returncode()
        if version.read_bytes() == typed.read_bytes():
            raise AssertionError('ignored version edit')
    (ROOT / 'reducer.js').write_text(changed)
    shutil.copyfile(p.NODE / 'worker.js', ROOT / 'worker.js')
    with TemporaryDirectory(dir=ROOT) as d:
        cache = Path(d)
        builds = {'cold': build(typed, cache), 'warm': build(typed, cache), 'edit': build(edited, cache)}
        altered = p.run(['node', ROOT / 'worker.js'], saved)
        p.check('edited application', p.run([builds['edit']['binary']], saved), altered)
        if altered == p.run(['node', p.NODE / 'worker.js'], saved):
            raise AssertionError('inert edit')
        builds['restore'] = build(typed, cache)
        if builds['warm']['rebuilt'] or builds['edit']['rebuilt'] != ['application'] or builds['restore']['rebuilt']:
            raise AssertionError(builds)
        if builds['edit']['pins']['runtime_key'] != builds['cold']['pins']['runtime_key']:
            raise AssertionError('unchanged runtime identity lost')
        shutil.copy2(builds['restore']['binary'], ROOT / 'worker')
        for label, path, old, new in [('version', version, 'current.version + 1', 'current.version + 2'),
                                      ('prime', prime, '0x100000001b3n', '0x100000001b5n'),
                                      ('addition', addition, 'hash * prime', 'hash + prime')]:
            (ROOT / 'reducer.js').write_text(source.replace(old, new))
            variant = build(path, cache)
            expected = p.run(['node', ROOT / 'worker.js'], saved)
            if expected == p.run(['node', p.NODE / 'worker.js'], saved):
                raise AssertionError('inert arithmetic control')
            p.check(label, p.run([variant['binary']], saved), expected)
            variant['stdout_sha256'] = p.digest(expected)
            builds[label] = variant
        alternate = ROOT / 'runtime_change.rs'
        alternate.write_text(typed.read_text().replace('thread_local!', '// runtime edit\nthread_local!', 1))
        builds['runtime_edit'] = build(alternate, cache)
        if set(builds['runtime_edit']['rebuilt']) != {'runtime', 'application'}:
            raise AssertionError('runtime invalidation')
        p.check('runtime edit', p.run([builds['runtime_edit']['binary']], saved), p.run(['node', p.NODE / 'worker.js'], saved))
        runtime = cache / 'runtime' / builds['cold']['pins']['runtime_key'] / 'libruntime_pack.rlib'
        runtime.write_bytes(b'corrupt')
        builds['runtime_repair'] = build(typed, cache)
        if ('runtime' not in builds['runtime_repair']['rebuilt']
                or p.digest(runtime.read_bytes()) != builds['cold']['pins']['runtime_artifact']
                or builds['runtime_repair']['executable_sha256'] != builds['cold']['executable_sha256']):
            raise AssertionError('runtime repair failed')
        # A damaged artifact must never be returned as a hit. Rebuild or
        # refuse it before running anything from that cache entry.
        damaged = Path(builds['runtime_edit']['binary'])
        expected_pin = p.digest(damaged.read_bytes())
        damaged.write_bytes(b'corrupt')
        attempt = subprocess.run([PACKER, alternate, cache], capture_output=True, timeout=120, check=False)
        if attempt.returncode == 0:
            restored = json.loads(attempt.stdout)
            if p.digest(Path(restored['binary']).read_bytes()) != expected_pin:
                raise AssertionError('cache returned damaged executable')
            builds['corruption'] = 'repaired'
        else:
            builds['corruption'] = 'refused'
    # Keep a separate persistent cache. The isolated invalidation experiment
    # above should never damage an approved or previously used cache entry.
    builds['persistent'] = build(typed, ROOT / 'pack-cache')
    shutil.copy2(builds['persistent']['binary'], ROOT / 'worker')
    # The temporary build paths expire; only reproducible identities are packaged.
    for entry in builds.values():
        if isinstance(entry, dict):
            entry.pop('binary')
    control = build(generic, ROOT / 'generic-cache')
    generic_bin = control.pop('binary')
    builds['generic'] = control
    commands = {'node': ['node', p.NODE / 'worker.js'], 'manual': [p.NODE / 'build/node_pilot_rust_worker'],
                'generic': [generic_bin], 'typed': [ROOT / 'worker'],
                'retained': ['node', p.HERE / 'retained.cjs', ROOT / 'worker']}
    streams = regression_streams(saved)
    qualify(commands, streams, meta, builds, typed, python, args, saved, negatives)


def regression_streams(saved):
    streams = {'saved': saved, 'bounds': FULL_EXAMPLE, 'guards': p.guard_stream()}
    # Reverse key insertion order, reinsert a deleted key and retain the
    # boundary count. Sorted keys must match JS even after the table changes.
    boundary = [{'op': 'add', 'key': f'key{32-i}', 'seq': i + 1, 'value': -i} for i in range(32)]
    boundary.extend([{'op': 'snapshot'}, {'op': 'del', 'key': 'key2', 'seq': 33},
                     {'op': 'add', 'key': 'key2', 'seq': 34, 'value': 9007199254740991},
                     {'op': 'snapshot'}, {'op': 'shutdown'}])
    streams['key_order'] = ''.join(json.dumps(c, separators=(',', ':')) + '\n' for c in boundary).encode()
    # Exercise the line budget independently of the live-key bound.
    streams['long_read'] = b'{"op":"get","key":"none"}\n' * 4095 + b'{"op":"shutdown"}\n'
    for seed in [94, 193, 389, 773, 1543, 3079, 40009]:
        streams[str(seed)] = generate_workload(seed, 1200 if seed == 40009 else 900)[0]
    return streams


def qualify(commands, streams, meta, builds, typed, python, args, saved, negatives):
    proof = {}
    save(ROOT / 'contract.json', meta['contract'])
    previous = json.loads((p.RESULTS / 'manifest.json').read_bytes())['streams']
    for key, data in streams.items():
        expected = p.run(commands['node'], data)
        for name, command in commands.items():
            p.check(name, p.run(command, data), expected)
        (ROOT / 'input').write_bytes(data)
        (ROOT / 'output').write_bytes(expected)
        trace = [p.GEN, '--trace', ROOT / 'contract.json', ROOT / 'input', ROOT / 'output']
        p.run(trace)
        (ROOT / 'output').write_bytes(expected.replace(b'"type":"shutdown"', b'"type":"unexpected"'))
        if subprocess.run(trace, check=False, capture_output=True, timeout=10).returncode != 1:
            raise AssertionError('terminal drift accepted')
        proof[key] = {'input': p.digest(data), 'output': p.digest(expected), 'lines': len(expected.splitlines())}
        if key in previous and previous[key]['stdout'] != proof[key]['output']:
            raise AssertionError('previous parity lost')
    if not previous.keys() <= proof.keys():
        raise AssertionError('missing earlier stream')
    timings = {key: measure(commands, streams[key]) for key in ['saved', '40009']}
    costs = {}
    for key, name in [('node', 'node'), ('rust', 'typed')]:
        startup = median(ready(commands[name]) for _ in range(7))
        costs[key] = {'ready_ms_median': startup, 'steady_pss_kib_median': timings['saved']['median_kib'][name],
                      'workload_ms_median': max(0, timings['saved']['median_ms'][name] - startup)}
    package = ROOT / 'package'
    package.mkdir(exist_ok=True)
    for path in [p.NODE / 'worker.js', p.SOURCE, typed, p.HERE / 'typed_runtime.rs', p.HERE / 'stream.rs', ROOT / 'worker']:
        shutil.copy2(path, package / path.name)
    shutil.copyfile(ROOT / 'typed.json', package / 'graph.json')
    save(package / 'contract.json', meta['contract'])
    save(package / 'inference.json', meta['inference'])
    save(package / 'build.json', builds)
    save(package / 'qualification.json', proof)
    pins = {path.name: p.digest(path.read_bytes()) for path in package.iterdir() if path.name != 'manifest.json'}
    manifest = {'schema': 'ozma.specialized/1', 'pins': pins, 'qualified': True, 'domain': 'bounded-stream/1',
                'generator': p.digest(p.GEN.read_bytes()), 'packer': p.digest(PACKER.read_bytes()),
                'saved_input': proof['saved']['input'], 'saved_output': proof['saved']['output'], 'costs': costs,
                'extractor': json.loads((ROOT / 'typed.json').read_bytes())['nodes'][0]['attrs']['extractor']}
    save(package / 'manifest.json', manifest)
    pin = p.digest((package / 'manifest.json').read_bytes())
    report = resident(args.host.absolute(), python, package, pin, saved, generate_workload(98133, 800)[0])
    for name in ['typed.rs', 'build.json', 'qualification.json', 'manifest.json', 'inference.json']:
        shutil.copy2(package / name, RESULTS / name)
    save(RESULTS / 'report.json', {'timings': timings, 'resident': report, 'manifest_sha256': pin,
                                   'rejected': negatives})
    print(pin, [t['median_ms'] for t in timings.values()])


if __name__ == '__main__':
    main()
