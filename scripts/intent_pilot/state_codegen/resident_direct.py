"""M6 integration experiment for the opt-in persistent direct resident candidate."""

import argparse
import json
import shutil
import sys
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from time import perf_counter_ns

import pilot as p
from contract_probe import generate_workload
from resident_check import send, start
from specialized import ready

HERE = p.HERE
REPORT = HERE / 'direct/report.json'
SOURCES = HERE / 'direct'
BUILD = HERE / 'build/direct'
BUILDER = HERE / 'target/release/functions'
OUTPUT = HERE / 'direct-resident.json'
SCHEMA = 'ozma.direct-resident/1'
NODE = ['node', p.NODE / 'worker.js']
DEFAULT_HOST = Path('ocelot/runners/component_host/target/release/component-host')


def save(path, data):
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + '\n')


def exchange(child, stream, expected, mode='native', implementation=None, **flags):
    started = perf_counter_ns()
    reply = send(child, {'enabled': True, 'retained': False, 'input': stream.decode(), **flags})
    elapsed = p.elapsed(started)
    actual = reply.pop('output', '').encode()
    if actual != expected:
        raise AssertionError(('output mismatch', reply, len(actual), len(expected)))
    if reply.get('mode') != mode:
        raise AssertionError(reply)
    if implementation is not None and reply.get('implementation') != implementation:
        raise AssertionError(reply)
    return reply, elapsed


def replace_file(path, data):
    mode = path.stat().st_mode & 0o777
    temporary = path.with_name(path.name + '.tmp')
    temporary.write_bytes(data)
    temporary.chmod(mode)
    temporary.replace(path)


def children(pid):
    try:
        return [int(item) for item in Path(f'/proc/{pid}/task/{pid}/children').read_text().split()]
    except OSError:
        return []


def command(host, python, cache, option=None, package=None, pin=None):
    result = [str(host), str(p.PILOT), str(python), str(cache)]
    if option == 'direct':
        result += ['--persistent-candidate', str(package), pin]
    elif option == 'k':
        result += ['--candidate', str(package), pin]
    return result


def load_existing():
    report = json.loads(REPORT.read_text())
    catalog = json.loads((p.NODE / 'catalog.json').read_text())
    for name in ['main.rs', 'kernel_key.rs', 'kernel_checksum.rs']:
        expected = report['sources'][name]
        if p.digest((SOURCES / name).read_bytes()) != expected:
            raise AssertionError(('stale direct source', name))
        if p.digest((BUILD / 'base' / name).read_bytes()) != expected:
            raise AssertionError(('stale direct build source', name))
    info = json.loads(p.run([BUILDER, BUILD / 'base', BUILD / 'cache']))
    binary = Path(info['binary'])
    if info['pins'] != report['local']['pins']:
        raise AssertionError(('direct binary pins drifted', info['pins']))
    if p.digest(binary.read_bytes()) != info['pins']['main']:
        raise AssertionError('cached direct binary drift')
    saved = (p.NODE / 'results/workload.jsonl').read_bytes()
    if p.digest(saved) != catalog['pins']['workload'] or p.digest(saved) != report['qualification']['saved']['input']:
        raise AssertionError('saved input drift')
    saved_ref = p.run(NODE, saved)
    if p.digest(saved_ref) != catalog['stdout_sha256'] or p.digest(saved_ref) != report['qualification']['saved']['output']:
        raise AssertionError('saved output drift')
    unseen = generate_workload(40009, 1200)[0]
    if p.digest(unseen) != report['qualification']['40009']['input']:
        raise AssertionError('unseen input drift')
    unseen_ref = p.run(NODE, unseen)
    if p.digest(unseen_ref) != report['qualification']['40009']['output']:
        raise AssertionError('unseen output drift')
    graph = (BUILD / 'base.json').read_bytes()
    if p.digest(graph) != report['graph']:
        raise AssertionError('graph drift')
    extractor = json.loads(graph)['nodes'][0]['attrs']['extractor']
    if extractor != catalog['extractor']:
        raise AssertionError('extractor drift')
    return report, catalog, info, binary, saved, saved_ref, unseen, unseen_ref, extractor


def make_manifest(report, catalog, binary, extractor, folder):
    folder.mkdir(parents=True, exist_ok=True)
    files = {
        'worker.js': p.NODE / 'worker.js',
        'reducer.js': p.SOURCE,
        'main.rs': SOURCES / 'main.rs',
        'kernel_key.rs': SOURCES / 'kernel_key.rs',
        'kernel_checksum.rs': SOURCES / 'kernel_checksum.rs',
        'report.json': REPORT,
    }
    for name, source in files.items():
        shutil.copy2(source, folder / name)
    shutil.copy2(binary, folder / 'worker')
    (folder / 'worker').chmod(0o700)
    # Use cold readiness as a conservative estimate even for a warm child.
    saved_ms = report['timings']['saved']['median_ms']
    saved_kib = report['timings']['saved']['median_kib']

    def costs(arm):
        startup = median(ready(NODE if arm == 'node' else [binary]) for _ in range(7))
        return {
            'ready_ms_median': startup,
            'workload_ms_median': max(0.0, saved_ms[arm] - startup),
            'steady_pss_kib_median': saved_kib[arm],
        }

    pins = {name: p.digest((folder / name).read_bytes()) for name in sorted([*files, 'worker'])}
    manifest = {
        'schema': SCHEMA,
        'qualified': True,
        'domain': catalog['domain'],
        'extractor': extractor,
        'saved_input': catalog['pins']['workload'],
        'saved_output': catalog['stdout_sha256'],
        'generator': report['generator'],
        'builder': report['builder'],
        'graph': report['graph'],
        'pins': pins,
        'costs': {'node': costs('node'), 'rust': costs('direct')},
    }
    save(folder / 'manifest.json', manifest)
    return manifest, p.digest((folder / 'manifest.json').read_bytes())


def repeated_test(host, python, package, pin, saved, saved_ref, unseen, unseen_ref):
    with TemporaryDirectory() as d:
        cmd = command(host, python, Path(d) / 'cache.json', 'direct', package, pin)
        with start(cmd) as child:
            runs = {'saved': [], 'unseen': []}
            worker_ids = set()
            for index in range(10):
                arms = [('saved', saved, saved_ref), ('unseen', unseen, unseen_ref)]
                if index % 2:
                    arms.reverse()
                for label, stream, reference in arms:
                    reply, elapsed = exchange(child, stream, reference, implementation='direct')
                    current = children(child.pid)
                    if len(current) != 1:
                        raise AssertionError(('direct child topology', current))
                    worker_ids.add(current[0])
                    runs[label].append({'ms': elapsed, 'qualification': reply['qualification']})
            if len(worker_ids) != 1:
                raise AssertionError(('persistent child was not reused', worker_ids))
            worker = next(iter(worker_ids))
            reset_a = (
                b'{"op":"snapshot"}\n'
                b'{"op":"add","key":"reset_probe","seq":1,"value":7}\n'
                b'{"op":"snapshot"}\n{"op":"shutdown"}\n'
            )
            reset_b = (
                b'{"op":"snapshot"}\n'
                b'{"op":"get","key":"reset_probe"}\n'
                b'{"op":"add","key":"reset_probe","seq":1,"value":9}\n'
                b'{"op":"get","key":"reset_probe"}\n{"op":"shutdown"}\n'
            )
            reset_refs = {name: p.run(NODE, data) for name, data in [('seed', reset_a), ('reset', reset_b)]}
            reset = []
            for round_index in range(2):
                for label, stream in [('seed', reset_a), ('reset', reset_b)]:
                    reply, elapsed = exchange(child, stream, reset_refs[label], implementation='direct')
                    if children(child.pid) != [worker]:
                        raise AssertionError('reset changed persistent child')
                    reset.append({
                        'round': round_index + 1,
                        'stream': label,
                        'ms': elapsed,
                        'input_sha256': p.digest(stream),
                        'output_sha256': p.digest(reset_refs[label]),
                        'qualification': reply['qualification'],
                    })
            fallback = {}
            for label, flags, expected in [
                ('disabled', {'enabled': False}, 'disabled or retained'),
                ('retained', {'retained': True}, 'disabled or retained'),
                ('bridge', {'bridge_us': 1_000_000}, 'placement'),
            ]:
                reply, elapsed = exchange(child, saved, saved_ref, 'engine', **flags)
                if expected not in reply.get('reason', ''):
                    raise AssertionError((label, reply))
                if children(child.pid) != [worker]:
                    raise AssertionError(('control disturbed child', label))
                fallback[label] = {'mode': 'engine', 'reason': reply['reason'], 'ms': elapsed}
            outside = b'{"op":"unknown"}\n{"op":"shutdown"}\n'
            outside_ref = p.run(NODE, outside)
            reply, elapsed = exchange(child, outside, outside_ref, 'engine')
            if 'outside contract' not in reply.get('reason', ''):
                raise AssertionError(reply)
            fallback['outside_contract'] = {'mode': 'engine', 'reason': reply['reason'], 'ms': elapsed}
            too_big = b'{"op":"get","key":"' + b'a' * 131072 + b'"}\n'
            aborted = send(child, {'input': too_big.decode(), 'enabled': True, 'retained': False})
            if aborted.get('mode') != 'abort' or aborted.get('error') != 'stream budget':
                raise AssertionError(aborted)
            fallback['stream_budget'] = aborted
            reply, elapsed = exchange(child, saved, saved_ref, implementation='direct')
            if children(child.pid) != [worker]:
                raise AssertionError('fallback controls replaced persistent child')
            result = {
                'samples': 10,
                'worker_pid_count': len(worker_ids),
                'child_reused': True,
                'runs': {label: [item['ms'] for item in values] for label, values in runs.items()},
                'median_ms': {label: median(item['ms'] for item in values) for label, values in runs.items()},
                'qualification': {label: sorted({item['qualification'] for item in values})
                                  for label, values in runs.items()},
                'reset': reset,
                'fallback': fallback,
                'post_fallback_reused': True,
                'post_fallback_ms': elapsed,
            }
            return result


def recycle_test(host, python, package, pin):
    shutdown = b'{"op":"shutdown"}\n'
    reference = p.run(NODE, shutdown)
    with TemporaryDirectory() as d:
        cmd = command(host, python, Path(d) / 'cache.json', 'direct', package, pin)
        with start(cmd) as child:
            counts = {}
            for _ in range(65):
                exchange(child, shutdown, reference, implementation='direct')
                current = children(child.pid)
                if len(current) != 1:
                    raise AssertionError(('recycle topology', current))
                counts[current[0]] = counts.get(current[0], 0) + 1
            if len(counts) < 2 or max(counts.values()) > 63:
                raise AssertionError(('session bound failed', counts))
            return {
                'requests': 65,
                'workers': [{'pid': pid, 'sessions': count} for pid, count in counts.items()],
                'max_sessions_per_worker': max(counts.values()),
                'recycled_before_64': True,
            }


def drift_test(host, python, package, pin, saved, saved_ref):
    with TemporaryDirectory() as d:
        snapshot = Path(d) / 'package'
        shutil.copytree(package, snapshot)
        cache = Path(d) / 'cache.json'
        cmd = command(host, python, cache, 'direct', snapshot, pin)
        records = {}
        with start(cmd) as child:
            exchange(child, saved, saved_ref, implementation='direct')
            current = children(child.pid)
            if len(current) != 1:
                raise AssertionError(('drift topology', current))
            worker = current[0]
            for name in ['worker.js', 'reducer.js', 'main.rs', 'kernel_key.rs', 'kernel_checksum.rs', 'report.json']:
                path = snapshot / name
                original = path.read_bytes()
                path.write_bytes(original + b' ')
                reply, _ = exchange(child, saved, saved_ref, 'engine')
                expected = f'direct candidate drift: {name}'
                if expected not in reply.get('reason', ''):
                    raise AssertionError((name, reply))
                if worker in children(child.pid):
                    raise AssertionError(('drift child survived', name))
                path.write_bytes(original)
                exchange(child, saved, saved_ref, implementation='direct')
                current = children(child.pid)
                if len(current) != 1 or current[0] == worker:
                    raise AssertionError(('drift did not recycle child', name, current))
                worker = current[0]
                records[name] = {'fallback_reason': reply['reason'], 'child_invalidated': True}
            path = snapshot / 'worker'
            original = path.read_bytes()
            replace_file(path, original + b' ')
            reply, _ = exchange(child, saved, saved_ref, 'engine')
            if 'direct executable drift' not in reply.get('reason', ''):
                raise AssertionError(('worker drift', reply))
            if worker in children(child.pid):
                raise AssertionError('worker executable child survived')
            replace_file(path, original)
            exchange(child, saved, saved_ref, implementation='direct')
            current = children(child.pid)
            if len(current) != 1 or current[0] == worker:
                raise AssertionError(('worker drifts did not recycle', current))
            worker = current[0]
            records['worker'] = {'fallback_reason': reply['reason'], 'child_invalidated': True}
            path = snapshot / 'manifest.json'
            original_manifest = path.read_bytes()
            path.write_bytes(original_manifest + b' ')
            reply, _ = exchange(child, saved, saved_ref, 'engine')
            if 'direct manifest changed' not in reply.get('reason', ''):
                raise AssertionError(('manifest drift', reply))
            if worker in children(child.pid):
                raise AssertionError('manifest drift child survived')
            path.write_bytes(original_manifest)
            exchange(child, saved, saved_ref, implementation='direct')
            current = children(child.pid)
            if len(current) != 1 or current[0] == worker:
                raise AssertionError(('manifest drift did not recycle', current))
            records['manifest.json'] = {'fallback_reason': reply['reason'], 'child_invalidated': True}
        with start(command(host, python, cache, 'direct', snapshot, '0' * 64)) as child:
            reply, _ = exchange(child, saved, saved_ref, 'engine')
            if 'direct manifest changed' not in reply.get('reason', ''):
                raise AssertionError(('wrong pin', reply))
            records['wrong_pin'] = {'fallback_reason': reply['reason']}
        manifest_path = snapshot / 'manifest.json'
        original = manifest_path.read_bytes()
        manifest = json.loads(original)
        manifest['qualified'] = False
        save(manifest_path, manifest)
        bad_pin = p.digest(manifest_path.read_bytes())
        with start(command(host, python, cache, 'direct', snapshot, bad_pin)) as child:
            reply, _ = exchange(child, saved, saved_ref, 'engine')
            if 'direct candidate scope mismatch' not in reply.get('reason', ''):
                raise AssertionError(('unqualified', reply))
            records['unqualified'] = {'fallback_reason': reply['reason']}
        manifest_path.write_bytes(original)
        return records


def post_launch_test(host, python, package, saved):
    results = {}
    with TemporaryDirectory() as d:
        for label, replacement, expected in [
            ('exited', '/bin/false', 'no replay'),
            ('bad_ready', '/bin/echo', 'ready mismatch'),
        ]:
            folder = Path(d) / label
            shutil.copytree(package, folder)
            shutil.copy2(replacement, folder / 'worker')
            (folder / 'worker').chmod(0o755)
            worker_pin = p.digest((folder / 'worker').read_bytes())
            report = json.loads((folder / 'report.json').read_text())
            report['local']['pins']['main'] = worker_pin
            save(folder / 'report.json', report)
            manifest = json.loads((folder / 'manifest.json').read_text())
            manifest['pins']['worker'] = worker_pin
            manifest['pins']['report.json'] = p.digest((folder / 'report.json').read_bytes())
            save(folder / 'manifest.json', manifest)
            pin = p.digest((folder / 'manifest.json').read_bytes())
            cmd = command(host, python, Path(d) / f'{label}-cache.json', 'direct', folder, pin)
            with start(cmd) as child:
                reply = send(child, {'input': saved.decode(), 'enabled': True, 'retained': False})
                if reply.get('mode') != 'abort' or expected not in reply.get('error', ''):
                    raise AssertionError((label, reply))
                results[label] = reply
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--host', type=Path, default=DEFAULT_HOST)
    args = parser.parse_args()
    host = args.host.absolute()
    python = Path(sys.executable).absolute()
    report, catalog, info, binary, saved, saved_ref, unseen, unseen_ref, extractor = load_existing()
    with TemporaryDirectory() as temp:
        root = Path(temp)
        package = root / 'package'
        manifest, pin = make_manifest(report, catalog, binary, extractor, package)
        default_cmd = command(host, python, root / 'manual-cache.json')
        with start(default_cmd) as child:
            manual, manual_ms = exchange(child, saved, saved_ref, implementation='manual')
        defaults = {'manual': {'implementation': manual['implementation'], 'ms': manual_ms}}
        k_package = HERE / 'build/typed/package'
        if k_package.is_dir():
            k_pin = p.digest((k_package / 'manifest.json').read_bytes())
            k_cmd = command(host, python, root / 'k-cache.json', 'k', k_package, k_pin)
            with start(k_cmd) as child:
                k_reply, k_ms = exchange(child, saved, saved_ref, implementation='specialized')
            defaults['k_candidate'] = {'implementation': k_reply['implementation'], 'ms': k_ms}
        result = {
            'schema': 'ozma.direct-resident.experiment/1',
            'manifest_schema': SCHEMA,
            'manifest_sha256': pin,
            'host_sha256': p.digest(host.read_bytes()),
            'package_pins': manifest['pins'],
            'manifest_costs': manifest['costs'],
            'functions': {'pins': info['pins'], 'rebuilt': info['rebuilt'], 'reused': info['reused']},
            'workloads': {
                'saved': {'input_sha256': p.digest(saved), 'output_sha256': p.digest(saved_ref)},
                'unseen': {'input_sha256': p.digest(unseen), 'output_sha256': p.digest(unseen_ref)},
            },
            'defaults': defaults,
            'repeated': repeated_test(host, python, package, pin, saved, saved_ref, unseen, unseen_ref),
            'session_recycling': recycle_test(host, python, package, pin),
            'drift': drift_test(host, python, package, pin, saved, saved_ref),
            'post_launch': post_launch_test(host, python, package, saved),
            'limitations': [
                'The manifest is unsigned and pins local artifacts; the operator supplies the digest out of band.',
                'Placement uses cold readiness and standalone costs, excluding host transport and verification.',
                'The candidate is qualified only for the saved stream and the bounded-stream contract.',
                'A persistent worker process is local to one host process and is not shared across host restarts.',
            ],
        }
        destination = BUILD / 'resident-package'
        shutil.copytree(package, destination, dirs_exist_ok=True)
        save(OUTPUT, result)
        print(pin, result['repeated']['median_ms'])


if __name__ == '__main__':
    main()
