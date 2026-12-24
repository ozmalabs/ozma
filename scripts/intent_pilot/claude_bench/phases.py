"""Compare matched synthetic CLI probes and sample actual diff process residency."""

import argparse
import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path
from statistics import median

import bundle
import psutil
from run import HERE, REVISION, digest, run

PROBE = '''import {test,expect,tier} from 'claude-code/testing'
import {inRepository} from './fixtures/in-repository'
import {SESSION} from './fixtures/session'
tier('builtin')
'''
CASE = '''test('case INDEX',async ($,on)=>{
  inRepository(on)
  ACTION
  expect(1).toBe(1)
})
'''


def profile(binary, root, env):
    samples = []
    processes = {}
    start = time.monotonic()
    with tempfile.TemporaryFile() as log, subprocess.Popen(
        [binary, 'plugin', 'test', 'mods/diff/'], cwd=root, env=env, stdout=log,
        stderr=subprocess.STDOUT, start_new_session=True,
    ) as child:
        parent = psutil.Process(child.pid)
        try:
            while child.poll() is None:
                now = round(time.monotonic() - start, 4)
                if now > 180:
                    raise TimeoutError('diff profile')
                totals = dict.fromkeys(['Pss', 'Pss_File', 'Pss_Anon', 'Private_Dirty', 'Rss'], 0)
                try:
                    group = [parent, *parent.children(recursive=True)]
                    for proc in group:
                        lines = Path(f'/proc/{proc.pid}/smaps_rollup').read_text().splitlines()
                        data = {line.split(':')[0]: int(line.split()[1]) for line in lines
                                if line.split(':')[0] in totals}
                        if data.keys() != totals.keys():
                            raise ValueError('Linux smaps_rollup with Pss_File required')
                        for key in totals:
                            totals[key] += data[key]
                        processes.setdefault(proc.pid, [now, now])[1] = now
                    samples.append({'t': now, 'count': len(group), **totals})
                except (psutil.NoSuchProcess, ProcessLookupError, FileNotFoundError):
                    pass  # discard partial tree samples
                time.sleep(0.05)
        finally:
            if child.poll() is None:
                os.killpg(child.pid, 9)
        log.seek(0)
        text = log.read()
        if child.returncode or b'402 pass' not in text or b'0 fail' not in text:
            raise RuntimeError(text[-500:])
    return {'peak_kib': max(samples, key=lambda s: s['Pss']), 'observed_windows_s': list(processes.values()),
            'samples': samples}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--repo', type=Path, required=True)
    cli.add_argument('--claude', type=Path, required=True)
    cli.add_argument('--esbuild', type=Path, required=True)
    args = cli.parse_args()
    binary = args.claude.resolve()
    base = json.loads((HERE / 'baseline.json').read_text())
    if digest(binary.read_bytes()) != base['binary_sha256']:
        raise ValueError('unexpected CLI')
    if subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=args.repo, text=True).strip() != REVISION:
        raise ValueError('unexpected revision')
    if subprocess.check_output(['git', 'status', '--porcelain'], cwd=args.repo):
        raise ValueError('dirty checkout')
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / 'work'
        mod = root / 'mods/diff'
        subprocess.run(['git', 'clone', '--quiet', args.repo.resolve(), root], check=True)
        env = {'HOME': tmp, 'TMPDIR': tmp, 'PATH': '/usr/bin:/bin', 'CI': 'true', 'LANG': 'C.UTF-8',
               'CLAUDE_CODE_ENABLE_FUNCTION_HOOKS': '1', 'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC': '1'}
        result = {'revision': REVISION, 'cli': base['binary_sha256'], 'probes': {}}
        entry = mod / 'hooks/register.ts'
        original = entry.read_text()
        result['bundle'] = bundle.apply(root, args.esbuild)
        packed = entry.read_text()
        entry.write_text(original)
        shutil.rmtree(root / '.git')
        for path in (mod / 'tests').rglob('*.test.ts*'):
            path.unlink()
        stub = 'import type {On} from "claude-code"\nexport function register(on: On) {}'
        arms = ['version', 'fixture', 'empty', 'loaded', 'session', 'bundle']
        for i in range(6):
            for arm in (arms if i % 2 == 0 else reversed(arms)):
                if arm == 'version':
                    start = time.perf_counter()
                    subprocess.check_output([binary, '--version'], cwd=root, env=env, timeout=20)
                    row = {'wall_s': time.perf_counter() - start}
                else:
                    entry.write_text(stub if arm == 'empty' else original)
                    if arm == 'bundle':
                        entry.write_text(packed)
                    action = '' if arm == 'fixture' else 'await $.session.start(SESSION)'
                    if arm == 'loaded':
                        entry.write_text(original.replace('export function register(on: On) {',
                            'export function register(on: On) {\n  return\n'))
                    (mod / 'tests/probe.test.ts').write_text(PROBE + ''.join(
                        CASE.replace('INDEX', str(j)).replace('ACTION', action) for j in range(8)))
                    row = run([binary, 'plugin', 'test', 'mods/diff/'], root, env)
                    if row['exit'] or len(row['cases']) != 8:
                        raise RuntimeError(row)
                result['probes'].setdefault(arm, []).append(row)
        result['median_s'] = {k: median(r['wall_s'] for r in rows) for k, rows in result['probes'].items()}
        print(result['median_s'], flush=True)
        shutil.rmtree(mod)
        shutil.copytree(args.repo / 'mods/diff', mod)
        result['profile'] = profile(binary, root, env)
        print(result['profile']['peak_kib'])
        entry.write_text(packed)
        result['bundle_profile'] = profile(binary, root, env)
        print(result['bundle_profile']['peak_kib'])
        (HERE / 'phases.json').write_text(json.dumps(result, indent=2) + '\n')


if __name__ == '__main__':
    main()
