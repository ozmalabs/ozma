"""Owned, independent worker sessions. Selection is delegated to the Rust CLI."""

import argparse
import json
import subprocess
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from ozagia.index.js_graph import aperture_input

ROOT = Path(__file__).resolve().parent / 'node_pilot'
FILES = {'worker': 'worker.js', 'reducer': 'reducer.js', 'binary': 'build/node_pilot_rust_worker',
         'native_source': 'rust_worker.rs', 'workload': 'results/workload.jsonl'}


def snapshot():
    files = {}
    for key, path in FILES.items():
        try:
            files[key] = (ROOT / path).read_bytes()
        except OSError:
            if key not in ('binary', 'native_source'):
                raise
    return files


def invoke(binary, request):
    return json.loads(subprocess.check_output([binary], input=json.dumps(request).encode(),
                                              timeout=10, stderr=subprocess.PIPE))


def check_groups(binary):
    # Mixed, synthetic placement: a shared renderer and a separate worker.
    # Removing the renderer also requires the worker's state implementation.
    hosts = [{'id': 'ui', 'kib': 500, 'retained': False},
             {'id': 'compute', 'kib': 100, 'retained': False}]
    parts = [{'id': 'a', 'host': 'ui', 'eligible': True, 'native_kib': 20, 'requires': ['state']},
             {'id': 'b', 'host': 'ui', 'eligible': True, 'native_kib': 20, 'requires': []},
             {'id': 'state', 'host': 'compute', 'eligible': True, 'native_kib': 30, 'requires': []}]
    plans = {}
    for name, expected, savings in [('both', ['a', 'b', 'state'], 530),
                                    ('shared_ui', ['state'], 70),
                                    ('shared_compute', ['a', 'b', 'state'], 430),
                                    ('blocked_dependency', [], 0)]:
        hosts[0]['retained'] = name == 'shared_ui'
        hosts[1]['retained'] = name == 'shared_compute'
        parts[2]['eligible'] = name != 'blocked_dependency'
        plan = invoke(binary, {'problem': {'hosts': hosts, 'components': parts}})
        if plan['selected'] != expected or plan['saved_kib'] != savings:
            raise AssertionError((name, plan))
        plans[name] = plan
    return plans


def session(binary, catalog, files, costs, *, enabled=True, retained=False):
    try:
        decision = invoke(binary, {'catalog': catalog, 'graph': aperture_input(files['worker']),
                                   'observed': {k: sha256(v).hexdigest() for k, v in files.items()},
                                   'enabled': enabled, 'retained': retained, 'costs': costs})
    except (ValueError, OSError, subprocess.SubprocessError):
        decision = {'mode': 'engine', 'blocked': ['selection unavailable']}
    with TemporaryDirectory() as temp:
        folder = Path(temp)
        for key in ('worker', 'reducer'):
            (folder / FILES[key]).write_bytes(files[key])
        engine = ['node', 'worker.js']
        if decision['mode'] == 'native':
            executable = folder / 'worker'
            try:
                executable.write_bytes(files['binary'])
                executable.chmod(0o500)
                proc = subprocess.Popen([executable], cwd=folder, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
            except OSError:
                decision = {'mode': 'engine', 'blocked': ['native launch']}
        if decision['mode'] == 'engine':
            proc = subprocess.Popen(engine, cwd=folder, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        # Once input has been dispatched there is no retry, even on partial output.
        with proc:
            try:
                output, _ = proc.communicate(files['workload'], timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise
            if proc.returncode:
                raise RuntimeError('worker failed after dispatch; session aborted')
            if decision['mode'] == 'native' and sha256(output).hexdigest() != catalog.get('stdout_sha256'):
                raise RuntimeError('incomplete or changed native response; session aborted')
    return decision, output


def session_digest(*args, **kwargs):
    decision, output = session(*args, **kwargs)
    return decision, sha256(output).hexdigest()


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--binary', type=Path, required=True)
    args = cli.parse_args()
    measured = json.loads((ROOT / 'results/measure.json').read_text())
    costs = {k: int(measured['summary'][runtime]['steady_pss_kib_median'])
             for k, runtime in [('node', 'node'), ('native', 'rust')]}
    catalog = json.loads((ROOT / 'catalog.json').read_text())
    files = snapshot()
    results = {}
    for case, changes, options in [
        ('approved', {}, {}), ('disabled', {}, {'enabled': False}),
        ('retained', {}, {'retained': True}),
        ('reducer_drift', {'reducer': files['reducer'] + b'\n// revised'}, {}),
        ('worker_drift', {'worker': files['worker'] + b'\n// revised'}, {}),
        ('module_drift', {'worker': files['worker'].replace(b'node:fs', b'fs')}, {}),
        ('dynamic_module', {'worker': files['worker'].replace(b"require('node:fs')", b"require('node:' + 'fs')")}, {}),
        ('binary_drift', {'binary': b'unapproved'}, {}),
        ('source_drift', {'native_source': b'revised'}, {}),
        ('extractor_drift', {}, {'catalog': {**catalog, 'extractor': '0' * 64}}),
        ('no_savings', {}, {'costs': {**costs, 'native': costs['node'] + 1}}),
        ('no_catalog', {}, {'catalog': {}}), ('no_selector', {}, {'binary': ROOT / 'absent'}),
        ('restored', {}, {}),
    ]:
        params = {'binary': args.binary, 'catalog': catalog, 'costs': costs, **options}
        decision, digest = session_digest(files={**files, **changes}, **params)
        expected = 'native' if case in ('approved', 'restored') else 'engine'
        if decision['mode'] != expected or digest != measured['parity']['stdout_sha256']:
            raise AssertionError((case, decision, digest))
        if case == 'module_drift' and 'imports' not in decision['blocked']:
            raise AssertionError('import change was not observed')
        if case == 'reducer_drift' and {p['id'] for p in decision['components'] if p['eligible']} != {'worker'}:
            raise AssertionError('unchanged pack lost identity')
        results[case] = decision
    # Keep the actual selector in the loop; inject failures at the process boundary.
    spawn = subprocess.Popen
    attempts = []

    def fault(command, *pargs, **kwargs):
        if Path(command[0]).name == 'worker':
            attempts.append('native')
            if fail_before:
                raise OSError('simulated exec failure')
            return spawn([fault_program], *pargs, **kwargs)
        if command[0] == 'node':
            attempts.append('engine')
        return spawn(command, *pargs, **kwargs)

    with patch.object(subprocess, 'Popen', fault):
        fail_before = True
        decision, digest = session_digest(args.binary, catalog, files, costs)
        if attempts != ['native', 'engine'] or digest != measured['parity']['stdout_sha256']:
            raise AssertionError('failed exec did not fall back')
        results['launch_failure'] = decision
        fail_before = False
        for label, fault_program in [('post_launch_failure', '/bin/false'), ('empty_output', '/bin/true')]:
            attempts.clear()
            try:
                session(args.binary, catalog, files, costs)
            except RuntimeError as error:
                if attempts != ['native'] or 'session aborted' not in str(error):
                    raise
            else:
                raise AssertionError('worker failure was hidden')
            results[label] = {'mode': 'abort', 'replayed': False}
    decision, digest = session_digest(args.binary, catalog, {k: v for k, v in files.items() if k != 'binary'}, costs)
    if decision['mode'] != 'engine' or digest != measured['parity']['stdout_sha256']:
        raise AssertionError('missing native binary')
    results['missing_binary'] = decision
    # A changed input must execute the original engine and produce its own output.
    changed = {**files, 'workload': b'{"action":"shutdown"}\n'}
    decision, digest = session_digest(args.binary, catalog, changed, costs)
    if decision['mode'] != 'engine' or 'workload' not in decision['blocked'] or digest == measured['parity']['stdout_sha256']:
        raise AssertionError('unqualified input')
    results['input_drift'] = decision
    print(json.dumps({'costs_kib': costs, 'sessions': results, 'synthetic_groups': check_groups(args.binary),
                      'verified_output_sha256': measured['parity']['stdout_sha256']}, indent=2))


if __name__ == '__main__':
    main()
