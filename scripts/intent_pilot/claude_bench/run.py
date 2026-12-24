"""Benchmark Anthropic's public mod tests through the installed Claude Code CLI."""

import argparse
import hashlib
import json
import os
import re
import resource
import select
import shutil
import signal
import subprocess
import tempfile
import time
from pathlib import Path
from statistics import median

import psutil

HERE = Path(__file__).resolve().parent
REVISION = 'c0b4966359f4063b7c3fbf190e8fa3aa31c10c60'


def digest(data):
    return hashlib.sha256(data).hexdigest()


def usage():
    child = resource.getrusage(resource.RUSAGE_CHILDREN)
    return child.ru_utime + child.ru_stime, child.ru_minflt, child.ru_majflt


def run(command, repo, env, sample=False):
    before = usage()
    samples = []
    with tempfile.TemporaryFile() as log:
        start = time.perf_counter()
        deadline = start + 300
        with subprocess.Popen(command, cwd=repo, env=env, stdin=subprocess.DEVNULL, stdout=log,
                              stderr=subprocess.STDOUT, start_new_session=True) as proc:
            try:
                if sample:
                    root = psutil.Process(proc.pid)
                    while proc.poll() is None:
                        if time.perf_counter() >= deadline:
                            raise TimeoutError(command)
                        try:
                            processes = [root, *root.children(recursive=True)]
                            pss = sum(p.memory_full_info().pss for p in processes)
                            samples.append((pss // 1024, len(processes)))
                        except (psutil.NoSuchProcess, ProcessLookupError, FileNotFoundError):
                            continue
                        time.sleep(0.05)
                else:
                    # Avoid subprocess.wait(timeout)'s polling delay on short suites.
                    fd = os.pidfd_open(proc.pid)
                    try:
                        if not select.select([fd], [], [], 300)[0]:
                            raise TimeoutError(command)
                        proc.wait()
                    finally:
                        os.close(fd)
            finally:
                if proc.poll() is None:
                    os.killpg(proc.pid, signal.SIGKILL)
        wall = time.perf_counter() - start
        after = usage()
        log.seek(0)
        text = log.read().decode(errors='replace')
    cases = {}
    file = ''
    for line in text.splitlines():
        if line.endswith(('.test.ts:', '.test.tsx:')):
            file = line[:-1]
        match = re.match(r'^\((pass|fail|skip|todo)\) (.*?)(?: \[([0-9.]+)ms\])?$', line)
        if match:
            status, name, duration = match.groups()
            key = f'{file} :: {name}'
            if key in cases:
                raise ValueError(f'duplicate test identity: {key}')
            cases[key] = [status, float(duration) if duration else None]
    count = re.search(r'Ran (\d+) tests? across', text)
    if not cases or not count or len(cases) != int(count[1]):
        raise RuntimeError(text[-1200:])
    summary = {'wall_s': round(wall, 4), 'cpu_s': round(after[0] - before[0], 4),
               'minor_faults': after[1] - before[1], 'major_faults': after[2] - before[2],
               'exit': proc.returncode, 'cases': cases}
    if samples:
        summary.update(peak_tree_pss_kib=max(s[0] for s in samples),
                       max_processes=max(s[1] for s in samples), samples=len(samples))
    return summary


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--repo', type=Path, required=True)
    cli.add_argument('--claude', type=Path, required=True)
    cli.add_argument('--tsc', type=Path, required=True)
    cli.add_argument('--runs', type=int, default=3)
    cli.add_argument('--variant', choices=['base', 'parse', 'view', 'combined', 'tail', 'layout', 'bundle', 'wasm'], default='base')
    cli.add_argument('--esbuild', type=Path)
    cli.add_argument('--output', type=Path, required=True)
    args = cli.parse_args()
    repo, binary = args.repo.resolve(), args.claude.resolve()
    if args.runs < 1:
        cli.error('--runs must be positive')
    if args.output.resolve() == (HERE / 'baseline.json').resolve():
        cli.error('choose an output distinct from the original recorded baseline')

    def git(*cmd):
        return subprocess.check_output(['git', *cmd], cwd=repo, text=True).strip()

    if git('rev-parse', 'HEAD') != REVISION or git('status', '--porcelain'):
        raise ValueError('use a clean checkout at ' + REVISION)
    mods = sorted(d.parent for d in repo.glob('mods/*/tests') if d.is_dir())
    files = sorted(str(f.relative_to(repo)) for mod in mods for f in mod.rglob('*.test.ts*'))
    with binary.open('rb') as stream:
        binary_sha = hashlib.file_digest(stream, 'sha256').hexdigest()
    result = {'revision': REVISION, 'binary_sha256': binary_sha, 'files': files, 'runs': [], 'variant': args.variant}
    identities = {}
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp) / 'work'
        if args.variant in ('bundle', 'wasm'):
            import bundle
            if not args.esbuild:
                cli.error('supply --esbuild for bundle')
            subprocess.run(['git', 'clone', '--quiet', repo, work], check=True)
            subprocess.run([args.tsc.absolute(), '-p', 'mods/tsconfig.json'], cwd=work, check=True, timeout=120)
            result['bundle'] = bundle.apply(work, args.esbuild)
            if args.variant == 'wasm':
                result['wasm'] = bundle.wasm(work)
            shutil.rmtree(work / '.git')
        else:
            shutil.copytree(repo / 'mods', work / 'mods')
        if args.variant in ('tail', 'layout'):
            import tail
            result['tail'] = tail.apply(work)
        if args.variant in ('parse', 'combined'):
            import parse
            result['parser'] = parse.apply(work)
        if args.variant in ('view', 'combined', 'layout'):
            import view
            subprocess.run(['git', 'clone', '--quiet', '--local', '--bare', repo, work / '.git'], check=True)
            result['view'] = view.apply(work)
            shutil.rmtree(work / '.git')
        changed = {}
        for path in (work / 'mods').rglob('*'):
            if path.is_file() and (not (repo / path.relative_to(work)).exists() or
                                   path.read_bytes() != (repo / path.relative_to(work)).read_bytes()):
                key = str(path.relative_to(work))
                if not key.startswith('mods/diff/hooks/'):
                    raise ValueError('unexpected change: ' + key)
                changed[key] = digest(path.read_bytes())
        if bool(changed) != (args.variant != 'base'):
            raise ValueError('candidate mismatch')
        result['changed'] = changed
        snapshot = {str(f.relative_to(work)): digest(f.read_bytes()) for f in (work / 'mods').rglob('*') if f.is_file()}
        expected = {str(f.relative_to(repo)) for f in (repo / 'mods').rglob('*') if f.is_file()}
        if args.variant == 'wasm':
            expected.add(bundle.WASM)
        if set(snapshot) != expected:
            raise ValueError('unexpected file addition or deletion')
        if any(snapshot[key] != digest((repo / key).read_bytes()) for key in files):
            raise ValueError('test drift')
        env = {'HOME': tmp, 'TMPDIR': tmp, 'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8', 'CI': 'true',
               'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC': '1', 'CLAUDE_CODE_ENABLE_FUNCTION_HOOKS': '1',
               'GIT_CONFIG_NOSYSTEM': '1'}
        for name, exe in [('claude', binary), ('typescript', args.tsc.absolute())]:
            result[name] = subprocess.check_output([exe, '--version'], cwd=repo, env=env, text=True).strip()
        flags = ['--noCheck'] if args.variant in ('bundle', 'wasm') else []
        subprocess.run([args.tsc.absolute(), '-p', 'mods/tsconfig.json', *flags], cwd=work, env=env, check=True, timeout=120)
        for trial in range(args.runs + 1):
            sample = trial == args.runs
            rows = {}
            for mod in mods:
                command = [binary, 'plugin', 'test', str(mod.relative_to(repo)) + '/']
                row = run(command, work, env, sample)
                cases = row.pop('cases')
                statuses = {k: v[0] for k, v in cases.items()}
                if identities.setdefault(mod.name, statuses) != statuses:
                    raise AssertionError(f'case or outcome drift: {mod.name}')
                row['test_ms'] = [cases[k][1] for k in sorted(cases)]
                rows[mod.name] = row
                print(trial, mod.name, len(cases), row['exit'], row['wall_s'], flush=True)
            if sample:
                result['profile'] = rows
            else:
                result['runs'].append(rows)
        if snapshot != {str(f.relative_to(work)): digest(f.read_bytes()) for f in (work / 'mods').rglob('*') if f.is_file()}:
            raise ValueError('benchmark tree changed during execution')
    if git('status', '--porcelain'):
        raise ValueError('upstream tree changed')
    result['identities'] = identities
    result['wall_s'] = [round(sum(r['wall_s'] for r in run.values()), 4) for run in result['runs']]
    result['median_s'] = median(result['wall_s'])
    result['identity_sha256'] = digest(json.dumps(identities, sort_keys=True).encode())
    args.output.write_text(json.dumps(result, indent=2, sort_keys=True) + '\n')
    print(result['wall_s'], result['median_s'])
    if any(r['exit'] for run in [*result['runs'], result['profile']] for r in run.values()):
        raise SystemExit(1)


if __name__ == '__main__':
    main()
