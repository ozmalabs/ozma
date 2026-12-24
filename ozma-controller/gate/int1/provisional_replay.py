#!/usr/bin/env python3
"""Capture provisional C0 evidence in a new private clone; never promote it."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
import check_replay_provenance as audit
from review_media_inventory import checked_source, digest, load, require

BASE = Path('docs/controller-migration/core-replay/baseline')
GATE = Path('ozma-controller/gate/int1')
OVERLAY = ('capabilities/core/core.json', 'docs/controller-migration/capability-map.json')
SANDBOX = ['bwrap', '--ro-bind', '/', '/', '--dev', '/dev', '--tmpfs', '/run',
           '--tmpfs', '/var/lib', '--unshare-net', '--unshare-pid', '--die-with-parent', '--proc', '/proc']


def save(path, data):
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + '\n')


def drift(original, fresh):
    require({p.name for p in original.glob('*.json')} == {p.name for p in fresh.glob('*.json')},
            'different record sets')
    changed = {}
    for path in sorted(original.glob('[0-9][0-9]-*.json')):
        other = fresh / path.name
        if path.read_bytes() != other.read_bytes():
            old, new = load(path), load(other)
            changed[path.name] = {
                'changed_steps': [i for i, (a, b) in enumerate(zip(old['steps'], new['steps'], strict=True), 1)
                                  if a != b],
                'comparison': audit.replay.compare_records(old, new),
            }
    a, b = (load(p / 'provenance.json') for p in (original, fresh))
    return {'provisional': True, 'changed_records': changed,
            'strict_mismatches': [k for k in audit.replay.PROVENANCE_STRICT if a[k] != b[k]],
            'provenance_changes': {k: [a.get(k), b.get(k)] for k in a.keys() | b.keys()
                                   if k not in a or k not in b or a[k] != b[k]}}


def capture(root, review):
    repo = root / 'repo'
    evidence = audit.check(review)
    row = evidence['comparisons']['default']
    require(row['generated_inputs_aligned'], 'unaligned candidate')
    require(repo.resolve() == repo and repo != audit.ROOT, 'expected private clone')
    require(subprocess.check_output(['git', 'rev-parse', '--show-toplevel'], cwd=repo, text=True).strip()
            == str(repo), 'unexpected clone root')
    save(root / 'review.json', evidence)
    hashes = load(review / 'report.json')['analysis']['candidate_output_hashes']
    for rel in OVERLAY:
        shutil.copyfile(checked_source(review, 'candidate/' + rel), checked_source(repo, rel))
        require(digest(repo / rel) == hashes[rel], f'changed candidate: {rel}')
    save(root / 'overlay.json', {rel: hashes[rel] for rel in OVERLAY})
    saved, common = audit.replay_inputs(repo)
    require(saved == audit.replay_inputs(audit.ROOT)[0], 'checkout provenance differs from HEAD')
    require(all(common[k] == row['values'][k] for k in common), 'harness or scenarios differ from HEAD')
    original = root / 'authoritative'
    (repo / BASE).rename(original)
    state = root / 'state'
    state.mkdir()
    (repo / BASE).mkdir()
    env = dict(PATH=os.environ['PATH'], HOME=str(state), TMPDIR=str(state), LANG='C.UTF-8',
               PYTHONDONTWRITEBYTECODE='1', PYTHONNOUSERSITE='1')
    mobile = repo / 'controller/mobile_state'
    mobile.mkdir(mode=0o700)
    cmd = SANDBOX + ['--bind', state, state, '--tmpfs', mobile]
    harness = [sys.executable, 'tools/controller_migration/core_replay.py']
    for mode in ('record', 'check'):
        writable = ['--bind', repo / BASE, repo / BASE] if mode == 'record' else []
        with (root / f'{mode}.log').open('w') as log:
            subprocess.run(cmd + writable + harness + ['--' + mode, '--coverage', '--repeat', '2'],
                           cwd=repo, env=env, stdout=log, stderr=subprocess.STDOUT, check=True)
    fresh, _ = audit.replay_inputs(repo)
    require(all(fresh[k] == v for k, v in row['values'].items()), 'capture inputs differ from review')
    require(fresh['coverage'], 'missing coverage')
    result = drift(original, repo / BASE)
    save(root / 'drift.json', result)
    print('Changed records:', len(result['changed_records']), 'strict drift:', result['strict_mismatches'], flush=True)


def summarize_gate(gate, baseline):
    summary = {}
    records = sorted(baseline.glob('[0-9][0-9]-*.json'))
    require(len(records) == 16, 'incomplete C0 reference')
    for mode in ('direct', 'edge'):
        comparison = load(gate / mode / 'comparison.json')
        require(set(comparison) == {p.stem for p in records}, f'incomplete {mode} comparison')
        steps = 0
        for path in records:
            reference = load(path)
            actual = load(gate / mode / path.name)
            require(actual['scenario'] == reference['scenario'] and len(actual['steps']) == len(reference['steps']),
                    f'incomplete {mode} record: {path.name}')
            steps += len(actual['steps'])
        require(steps == 307, f'unexpected {mode} step count')
        summary[mode] = {'steps': steps, 'scenarios': len(records), 'differences': Counter(
            d['severity'] for diffs in comparison.values() for d in diffs)}
    extra = load(gate / 'extra/summary.json')
    require(len(extra) == 5 and sum(row['steps'] for row in extra.values()) == 97, 'incomplete extras')
    summary['extra'] = extra
    return summary


def integrated(root):
    repo = root / 'repo'
    env = dict(os.environ, TMPDIR=str(root), OZMA_GATE_PYTHON=sys.executable, CARGO_BUILD_JOBS='2',
               CARGO_TARGET_DIR=str(repo / 'target'))
    status = subprocess.run([repo / GATE / 'run_local_c0.sh'], cwd=repo, env=env).returncode
    save(root / 'integrated.json', {'provisional': True, 'runner_exit': status})
    runs = list(root.glob('core-all-*'))
    require(len(runs) == 1 and (runs[0] / 'gate/report.md').is_file(), 'incomplete INT-1')
    run = runs[0]
    # Keep Unix socket paths short in the namespace's disposable /run.
    clean = dict(PATH=env['PATH'], HOME='/run', TMPDIR='/run', LANG='C.UTF-8',
                 PYTHONDONTWRITEBYTECODE='1', OZMA_GATE_SDK=env['OZMA_GATE_SDK'],
                 OZMA_GATE_EDGE=str(run / 'ozma-controller'), OZMA_GATE_TOOL=str(run / 'ozma-controller-auth'))
    cmd = SANDBOX + ['--tmpfs', repo / 'controller/mobile_state',
                     run / 'python', repo / GATE / 'proxy_stream_url_scenario.py']
    with (root / 'synthetic.log').open('w') as log:
        proxy = subprocess.run(cmd, cwd=repo, env=clean, stdout=log, stderr=subprocess.STDOUT)
    save(root / 'integrated.json', {'provisional': True, 'runner_exit': status, 'synthetic_exit': proxy.returncode})
    save(root / 'counts.json', summarize_gate(run / 'gate', repo / BASE))
    if status == 1:
        # Diagnose the recorded failure independently. Never replace the
        # runner's verdict, even if every rejected URL is accounted for.
        checker = Path(__file__).with_name('reconcile_proxy.py')
        with (root / 'proxy-reconciliation.json').open('w') as report:
            subprocess.run([sys.executable, '-B', checker, '--gate', run / 'gate'],
                           stdout=report, check=False)
    return status or proxy.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('review', type=Path)
    parser.add_argument('--integrated', action='store_true')
    args = parser.parse_args()
    if args.integrated and not all(os.environ.get(k) for k in ('OZMA_GATE_SDK', 'OZMA_GATE_WEBSOCKETS')):
        parser.error('--integrated requires OZMA_GATE_SDK and OZMA_GATE_WEBSOCKETS')
    root = Path(tempfile.mkdtemp(prefix='provisional-')).resolve()
    print('Provisional evidence:', root, flush=True)
    repo = root / 'repo'
    subprocess.run(['git', 'clone', '--quiet', '--shared', audit.ROOT, repo], check=True)
    (root / 'head.txt').write_bytes(subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=repo))
    capture(root, args.review.resolve())
    return integrated(root) if args.integrated else 0


if __name__ == '__main__':
    sys.exit(main())
