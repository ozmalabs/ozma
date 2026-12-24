"""Independent parity, restart, invalidation and launch timing for the Rust host."""

import argparse
import json
import shutil
import subprocess
from contextlib import contextmanager
from hashlib import sha256
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from time import perf_counter_ns

from contract_probe import generate_workload

HERE = Path(__file__).resolve().parent


@contextmanager
def start(command):
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        try:
            yield child
        finally:
            child.stdin.close()
            if child.wait(timeout=10):
                raise RuntimeError('host failed')


def send(child, request):
    child.stdin.write(json.dumps(request, separators=(',', ':')).encode() + b'\n')
    child.stdin.flush()
    return json.loads(child.stdout.readline())


def direct(payload):
    return subprocess.check_output(['node', HERE / 'node_pilot/worker.js'], input=payload, timeout=10)


def run(child, payload, expected, mode='native', **flags):
    reply = send(child, {'enabled': True, 'retained': False, 'input': payload.decode(), **flags})
    actual = reply.pop('output', '').encode()
    if actual != expected or reply['mode'] != mode:
        raise AssertionError((reply, len(actual), len(expected)))
    return reply


def elapsed(started):
    return round((perf_counter_ns() - started) / 1e6, 3)


def scenarios(command, root, payload, expected):
    cache = command[-1]
    evidence = {}
    before = perf_counter_ns()
    with start(command) as child:
        evidence['cold'] = run(child, payload, expected)
        evidence['cold_ms'] = elapsed(before)
        if cache.stat().st_mode & 0o777 != 0o600:
            raise AssertionError('cache file permissions')
        evidence['warm'] = run(child, payload, expected)
        if evidence['warm']['cache']['invalidated']:
            raise AssertionError('unexpected miss')
    # Remove the extractor from the test environment to prove a restart hit.
    before = perf_counter_ns()
    with start([command[0], root, root / 'no-python', cache]) as child:
        evidence['restart'] = run(child, payload, expected)
        evidence['restart_ms'] = elapsed(before)
    with start(command) as child:
        for key, flags in [('disabled', {'enabled': False}), ('retained', {'retained': True}),
                           ('expensive', {'bridge_us': 1000000})]:
            evidence[key] = run(child, payload, expected, 'engine', **flags)
        for key, invalidated in [('worker', ['worker']), ('reducer', ['reducer', 'worker'])]:
            path = root / f'node_pilot/{key}.js'
            original = path.read_bytes()
            path.write_bytes(original + b'\n// new version\n')
            changed = run(child, payload, expected, 'engine')
            if changed['cache']['invalidated'] != invalidated:
                raise AssertionError(changed)
            evidence[key] = changed
            path.write_bytes(original)
            run(child, payload, expected)
        path = root / 'node_pilot/build/node_pilot_rust_worker'
        original = path.read_bytes()
        path.write_bytes(b'wrong build')
        evidence['binary_change'] = run(child, payload, expected, 'engine')
        path.write_bytes(original)
        for seed in range(40, 45):
            stream, _ = generate_workload(seed, 300)
            reply = run(child, stream, direct(stream))
            if reply['qualification'] != 'contract':
                raise AssertionError(reply)
            evidence[f'new_{seed}'] = sha256(stream).hexdigest()
        bad = b'{"op":"add","key":"x","seq":9,"value":7}\n{"op":"shutdown"}\n'
        evidence['outside'] = run(child, bad, direct(bad), 'engine')
        hosts = [{'id': str(i), 'kib': 50, 'retained': False} for i in range(1000)]
        parts = [{'id': h['id'], 'host': h['id'], 'native_kib': 10, 'requires': [], 'eligible': True,
                  'js_us': 11, 'native_us': 5, 'bridge_us': 2, 'calls': 7} for h in hosts]
        result = send(child, {'problem': {'hosts': hosts, 'components': parts}})
        if (result['partitions'], result['saved_us'], result['saved_kib']) != (1000, 28000, 40000):
            raise AssertionError('partitioning')
        evidence['synthetic'] = {k: result[k] for k in ['partitions', 'saved_us', 'saved_kib']}
    data = json.loads(cache.read_bytes())
    data['components'][0]['aperture'] = ['wrong']
    cache.write_text(json.dumps(data))
    with start(command) as child:
        evidence['tampered'] = run(child, payload, expected, 'engine')
    cache.write_text('truncated')
    with start(command) as child:
        evidence['rebuilt'] = run(child, payload, expected)
    return evidence


def bench(child, payload):
    expected = direct(payload)
    run(child, payload, expected)
    samples = []
    for index in range(12):
        arms = ['native', 'direct', 'disabled']
        if index % 2:
            arms.reverse()
        offset = index // 2 % 3
        sample = {}
        for arm in arms[offset:] + arms[:offset]:
            before = perf_counter_ns()
            if arm == 'direct':
                if direct(payload) != expected:
                    raise AssertionError('direct mismatch')
            else:
                run(child, payload, expected, 'native' if arm == 'native' else 'engine', enabled=arm == 'native')
            sample[arm] = elapsed(before)
        samples.append(sample)
    return {'input_sha256': sha256(payload).hexdigest(), 'stdout_sha256': sha256(expected).hexdigest(),
            'runs_ms': samples, 'median_ms': {k: median(r[k] for r in samples) for k in samples[0]}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--host', type=Path, required=True)
    parser.add_argument('--python', type=Path, required=True)
    args = parser.parse_args()
    payload = (HERE / 'node_pilot/results/workload.jsonl').read_bytes()
    with TemporaryDirectory() as folder:
        root = Path(folder)
        shutil.copytree(HERE / 'node_pilot', root / 'node_pilot')
        shutil.copy(HERE / 'extract_snapshot.py', root)
        command = [args.host, root, args.python, root / 'cache.json']
        result = scenarios(command, root, payload, direct(payload))
        with start(command) as child:
            result['saved_stream'] = bench(child, payload)
            result['new_stream'] = bench(child, generate_workload(2181, 900)[0])
            rollup = Path(f'/proc/{child.pid}/smaps_rollup').read_text()
            result['idle_host_pss_kib'] = next(int(s.split()[1]) for s in rollup.splitlines() if s.startswith('Pss:'))
        result['host_sha256'] = sha256(args.host.read_bytes()).hexdigest()
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
