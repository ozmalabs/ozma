"""Build a local candidate package from the reducer graph and verify independent executions."""

import argparse
import itertools
import json
import shutil
import subprocess
import sys
from hashlib import sha256
from pathlib import Path
from statistics import median
from time import perf_counter_ns

HERE = Path(__file__).resolve().parent
PILOT = HERE.parent
NODE = PILOT / 'node_pilot'
BUILD = HERE / 'build'
RESULTS = HERE / 'results'
GEN = HERE / 'target/release/state_codegen'
WORKER = BUILD / 'target/release/derived_worker'
SOURCE = NODE / 'reducer.js'
sys.path.insert(0, str(PILOT))
from contract_probe import FULL_EXAMPLE, generate_workload


def digest(data):
    return sha256(data).hexdigest()


def run(cmd, data=None, cwd=HERE):
    return subprocess.check_output(cmd, input=data, cwd=cwd, timeout=120)


def elapsed(start):
    return round((perf_counter_ns() - start) / 1e6, 3)


def compile_worker():
    start = perf_counter_ns()
    run(['cargo', 'build', '--release', '--offline', '--quiet'], cwd=BUILD)
    return elapsed(start)


def graph(python, source):
    return json.loads(run([python, PILOT / 'extract_snapshot.py'], json.dumps({'reducer': source}).encode()))['reducer']


def generate(g):
    path = BUILD / 'graph.json'
    path.write_bytes(json.dumps(g, separators=(',', ':')).encode())
    raw = run([GEN, path, BUILD / 'worker.rs'])
    return json.loads(raw)


def reuse(source, package, manifest_pin):
    # Verify content before measuring the unchanged path. Rust reconstructs
    # both projections; the wrapper only supplies and reads immutable files.
    if source != (package / 'reducer.js').read_bytes():
        raise AssertionError('source mismatch')
    run([GEN, '--verify', package, manifest_pin])


def reject(g):
    path = BUILD / 'negative.json'
    path.write_bytes(json.dumps(g).encode())
    out = BUILD / 'unapproved.rs'
    out.unlink(missing_ok=True)
    proc = subprocess.run([GEN, path, out], capture_output=True, timeout=10, check=False)
    if not proc.returncode or out.exists():
        raise AssertionError('unexpected generated output')


def check(label, actual, expected):
    if actual != expected:
        for i, (a, b) in enumerate(itertools.zip_longest(actual.splitlines(), expected.splitlines())):
            if a != b:
                raise AssertionError((label, i, str(a)[:240], str(b)[:240]))
        raise AssertionError('line delimiters')


def pss(command, payload, expected):
    # Drain responses concurrently with feeding a full stream, stopping before shutdown.
    from concurrent.futures import ThreadPoolExecutor
    frames = payload.splitlines(keepends=True)
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        try:
            with ThreadPoolExecutor(1) as pool:
                def feed():
                    proc.stdin.write(b''.join(frames[:-1]))
                    proc.stdin.flush()
                writer = pool.submit(feed)
                out = b''.join(proc.stdout.readline() for _ in frames)
                writer.result(timeout=10)
            children = Path(f'/proc/{proc.pid}/task/{proc.pid}/children').read_text().split()
            if len(children) != int(len(command) == 3):
                raise AssertionError('unexpected process topology')
            value = 0
            for pid in [proc.pid, *children]:
                mem = Path(f'/proc/{pid}/smaps_rollup').read_text()
                value += next(int(line.split()[1]) for line in mem.splitlines() if line.startswith('Pss:'))
            tail = proc.communicate(frames[-1], timeout=10)[0]
            check('resident output', out + tail, expected)
            return value
        finally:
            if proc.poll() is None:
                proc.kill()


def bench(commands, data, expected):
    rows = []
    for order in itertools.permutations(commands):
        row = {}
        for name in order:
            start = perf_counter_ns()
            actual = run(commands[name], data)
            row[name] = elapsed(start)
            check(name, actual, expected)
        rows.append(row)
    samples = {key: [pss(cmd, data, expected) for _ in range(3)] for key, cmd in commands.items()}
    return {'launch_to_exit_ms': rows, 'median_ms': {key: median(r[key] for r in rows) for key in commands},
            'pss_kib': samples, 'median_kib': {key: median(values) for key, values in samples.items()}}


def guard_stream():
    return b'\n'.join([b'null', b'false', b'[]', b'{}', b'{"op":0}',
        b'{"op":"get","key":"bad key"}', b'{"op":"get","key":"__proto__"}',
        b'{"op":"add","key":"x","seq":1,"value":9007199254740992}',
        b'{"op":"add","key":"x","seq":1,"value":0}',
        b'{"op":"set","key":"x","seq":2,"value":false}',
        b'{"op":"snapshot"}', b'{"op":"shutdown"}', b''])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--python', required=True, type=Path)
    args = parser.parse_args()
    python = args.python.absolute()
    RESULTS.mkdir(exist_ok=True)
    BUILD.mkdir(exist_ok=True)
    run(['cargo', 'build', '--release', '--offline', '--quiet'])
    shutil.copyfile(HERE / 'worker.toml', BUILD / 'Cargo.toml')
    source = SOURCE.read_text()
    start = perf_counter_ns()
    g = graph(python, source)
    extraction = elapsed(start)
    start = perf_counter_ns()
    metadata = generate(g)
    lowering = elapsed(start)
    generated = (BUILD / 'worker.rs').read_bytes()
    if generate(g) != metadata or (BUILD / 'worker.rs').read_bytes() != generated:
        raise AssertionError('unstable generation')
    # Force just the worker source to rebuild. Dependencies may already be built.
    compilation = compile_worker()
    cached = compile_worker()
    commands = {'node': ['node', NODE / 'worker.js'], 'manual': [NODE / 'build/node_pilot_rust_worker'],
                'generated': [WORKER]}
    saved = (NODE / 'results/workload.jsonl').read_bytes()
    streams = {'saved': saved, 'bounds': FULL_EXAMPLE}
    streams['guards'] = guard_stream()
    for seed in [94, 193, 389, 773, 1543, 3079]:
        streams[str(seed)] = generate_workload(seed, 900)[0]
    proof = {}
    for key, data in streams.items():
        expected = run(commands['node'], data)
        for name in ['manual', 'generated']:
            check(name, run(commands[name], data), expected)
        proof[key] = {'input': digest(data), 'stdout': digest(expected), 'lines': len(expected.splitlines())}
    # A source edit must propagate through lowering and change the same outputs
    # as a separately run JS worker. Neither output may be the original trace.
    changed = source.replace('current.version + 1', 'current.version + 2')
    if changed == source:
        raise AssertionError('stale mutation')
    (BUILD / 'reducer.js').write_text(changed)
    shutil.copyfile(NODE / 'worker.js', BUILD / 'worker.js')
    mutation = generate(graph(python, changed))
    edited_ms = compile_worker()
    altered = run(['node', BUILD / 'worker.js'], saved)
    check('changed graph', run([WORKER], saved), altered)
    if digest(altered) == proof['saved']['stdout'] or mutation['rust_sha256'] == metadata['rust_sha256']:
        raise AssertionError('ignored changed operation')
    for old, new in [('keys.sort()', 'keys.reverse()'), ('state.seq = seq;', 'fetch(seq);'),
                     ('current.version + 1', 'current.version / 2'),
                     ('return hex;', 'return checksumOf(rows);')]:
        reject(graph(python, source.replace(old, new)))
    broken = json.loads(json.dumps(g))
    broken['edges'].remove(next(e for e in broken['edges'] if e['type'] == 'binds_to'))
    reject(broken)
    if generate(g) != metadata:
        raise AssertionError('restoration failed')
    restored_ms = compile_worker()
    expected = run(commands['node'], saved)
    commands['retained'] = ['node', HERE / 'retained.cjs', WORKER]
    timing = bench(commands, saved, expected)
    unseen = generate_workload(40009, 1200)[0]
    unseen_timing = bench(commands, unseen, run(commands['node'], unseen))
    # Package a tested local candidate. No installation into the live catalog.
    files = {'worker.js': NODE / 'worker.js', 'reducer.js': SOURCE, 'worker.rs': BUILD / 'worker.rs',
             'graph.json': BUILD / 'graph.json', 'Cargo.lock': BUILD / 'Cargo.lock',
             'runtime.rs': HERE / 'runtime.rs', 'stream.rs': HERE / 'stream.rs',
             'derived_worker': WORKER, 'generator': GEN, 'Cargo.toml': BUILD / 'Cargo.toml'}
    package = BUILD / 'candidate'
    package.mkdir(exist_ok=True)
    pins = {}
    for name, path in files.items():
        shutil.copy2(path, package / name)
        pins[name] = digest((package / name).read_bytes())
    if pins['graph.json'] != metadata['graph_sha256'] or pins['worker.rs'] != metadata['rust_sha256']:
        raise AssertionError('pin mismatch')
    facts = json.dumps(metadata['contract'], indent=2) + '\n'
    (package / 'contract.json').write_text(facts)
    pins['contract.json'] = digest(facts.encode())
    manifest = {'schema': 'ozma.derived-worker/1', 'approved': False, 'pins': pins, 'streams': proof,
                'dependencies': {'worker.js': ['reducer.js', 'node:fs'], 'derived_worker': ['worker.rs', 'Cargo.lock']},
                'extractor': g['nodes'][0]['attrs']['extractor'], 'rustc': run(['rustc', '--version']).decode().strip()}
    raw = json.dumps(manifest, indent=2, sort_keys=True) + '\n'
    (package / 'manifest.json').write_text(raw)
    verify = [GEN, '--verify', package, digest(raw.encode())]
    run(verify)
    for name in ['reducer.js', 'derived_worker', 'manifest.json', 'contract.json']:
        original = (package / name).read_bytes()
        (package / name).write_bytes(original + b' ')
        rejected = subprocess.run(verify, check=False, capture_output=True, timeout=10)
        (package / name).write_bytes(original)
        if rejected.returncode != 1:
            raise AssertionError(f'tampered {name} was accepted')
    run(verify)
    for key, data in streams.items():
        response = run([package / 'derived_worker'], data)
        if digest(response) != proof[key]['stdout']:
            raise AssertionError('packaged worker drift')
        (BUILD / 'input').write_bytes(data)
        (BUILD / 'output').write_bytes(response)
        trace = [GEN, '--trace', package / 'contract.json', BUILD / 'input', BUILD / 'output']
        run(trace)
        (BUILD / 'output').write_bytes(response.replace(b'"type":"shutdown"', b'"type":"unexpected"'))
        if subprocess.run(trace, capture_output=True, timeout=10, check=False).returncode != 1:
            raise AssertionError('unrecognized reply accepted')
    reuse_ms = []
    for _ in range(5):
        start = perf_counter_ns()
        reuse(SOURCE.read_bytes(), package, digest(raw.encode()))
        reuse_ms.append(elapsed(start))
    (RESULTS / 'manifest.json').write_text(raw)
    (RESULTS / 'contract.json').write_text(facts)
    shutil.copyfile(BUILD / 'worker.rs', RESULTS / 'worker.rs')
    report = {'build_ms': {'extract': extraction, 'lower': lowering, 'initial': compilation, 'unchanged': cached,
                           'edited': edited_ms, 'restored': restored_ms}, 'timing': timing,
              'new_stream_timing': unseen_timing, 'new_stream_sha256': digest(unseen),
              'graph_nodes': len(g['nodes']), 'changed_version_output': digest(altered), 'rejections': 5,
              'manifest_sha256': digest(raw.encode()), 'tamper_rejections': 4, 'verify_reuse_ms': reuse_ms,
              'output_lines': sum(v['lines'] for v in proof.values()), 'streams': len(proof)}
    (RESULTS / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
    print(json.dumps(report, indent=2))


if __name__ == '__main__':
    main()
