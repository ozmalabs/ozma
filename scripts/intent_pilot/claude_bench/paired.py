"""Alternate original and combined diff tests, excluding setup from CLI time."""

import argparse
import json
import shutil
import subprocess
import tempfile
from pathlib import Path
from time import perf_counter

import bundle
import parse
import tail
import view
from run import HERE, REVISION, digest, run


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--repo', type=Path, required=True)
    cli.add_argument('--claude', type=Path, required=True)
    cli.add_argument('--full', action='store_true', help='time all six upstream mod suites')
    cli.add_argument('--layout', action='store_true', help='compare width and linear suffix scan together')
    cli.add_argument('--esbuild', type=Path, help='compare single-entry diff bundle')
    cli.add_argument('--wasm', action='store_true', help='compare bundle with bundle plus Wasm')
    args = cli.parse_args()
    if (args.wasm and not args.esbuild) or (args.layout and args.esbuild):
        cli.error('use --esbuild for Wasm, or --layout alone')
    baseline = json.loads((HERE / 'baseline.json').read_text())
    if digest(args.claude.read_bytes()) != baseline['binary_sha256']:
        raise ValueError('CLI drift')
    results = {'revision': REVISION, 'binary_sha256': baseline['binary_sha256'], 'pairs': []}
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / 'work'
        subprocess.run(['git', 'clone', '--quiet', args.repo.resolve(), root], check=True)
        transform = tail if args.layout else parse
        label_key = 'layout' if args.layout else 'combined'
        paths = [root / transform.TARGET, root / view.TARGET_REL]
        if args.esbuild:
            paths = [root / bundle.TARGET]
            label_key = 'bundle'
        originals = [p.read_bytes() for p in paths]
        start = perf_counter()
        if args.esbuild:
            results['bundle'] = bundle.apply(root, args.esbuild)
        else:
            transform.apply(root)
            view.apply(root)
        results['transform_ms'] = (perf_counter() - start) * 1000
        control = 'base'
        if args.wasm:
            originals = [p.read_bytes() for p in paths]
            control = 'bundle'
            label_key = 'wasm'
            results['wasm'] = bundle.wasm(root)
            paths.append(root / bundle.WASM)
            originals.append(None)
        variants = {control: originals, label_key: [p.read_bytes() for p in paths]}
        pins = {str(p.relative_to(root)): digest(p.read_bytes()) for p in paths}
        if pins != json.loads((HERE / f'{label_key}.json').read_text())['changed']:
            raise ValueError('candidate drift')
        results['changed'] = pins
        shutil.rmtree(root / '.git')
        env = {'HOME': tmp, 'TMPDIR': tmp, 'PATH': '/usr/bin:/bin', 'CI': 'true', 'LANG': 'C.UTF-8',
               'CLAUDE_CODE_ENABLE_FUNCTION_HOOKS': '1', 'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC': '1'}
        for trial in range(4):
            pair = {}
            for label in (list(variants) if trial % 2 == 0 else list(reversed(variants))):
                for path, data in zip(paths, variants[label], strict=True):
                    if data is None:
                        path.unlink(missing_ok=True)
                    else:
                        path.write_bytes(data)
                rows = {}
                for mod in (sorted(baseline['identities']) if args.full else ['diff']):
                    row = run([args.claude.resolve(), 'plugin', 'test', f'mods/{mod}/'], root, env)
                    cases = row.pop('cases')
                    if row['exit'] or {key: val[0] for key, val in cases.items()} != baseline['identities'][mod]:
                        raise AssertionError(f'{mod} outcome drift')
                    rows[mod] = {'passed': len(cases), **row}
                pair[label] = rows['diff'] if not args.full else {
                    'mods': rows, **{k: round(sum(row[k] for row in rows.values()), 4)
                                     for k in ('passed', 'wall_s', 'cpu_s')}}
            print({k: v['wall_s'] for k, v in pair.items()}, flush=True)
            results['pairs'].append(pair)
    suffix = ('-' + label_key if label_key != 'combined' else '') + ('-full' if args.full else '')
    (HERE / f'paired{suffix}.json').write_text(json.dumps(results, indent=2) + '\n')


if __name__ == '__main__':
    main()
