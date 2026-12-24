"""Linux /proc I/O counters for a separate, untimed diff test pass."""

import argparse
import json
import shutil
import subprocess
import tempfile
from pathlib import Path

import parse
import view
from run import HERE, REVISION, run


def counters():
    return {k: int(v) for k, v in (line.split(':') for line in Path('/proc/self/io').read_text().splitlines())}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--repo', type=Path, required=True)
    cli.add_argument('--claude', type=Path, required=True)
    args = cli.parse_args()
    original = json.loads((HERE / 'baseline.json').read_text())
    if subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=args.repo, text=True).strip() != REVISION:
        raise ValueError('unexpected revision')
    result = {}
    with tempfile.TemporaryDirectory() as tmp:
        env = {'HOME': tmp, 'TMPDIR': tmp, 'PATH': '/usr/bin:/bin', 'CI': 'true', 'LANG': 'C.UTF-8',
               'CLAUDE_CODE_ENABLE_FUNCTION_HOOKS': '1', 'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC': '1'}
        for label in ['control', 'combined']:
            root = Path(tmp) / label
            subprocess.run(['git', 'clone', '--quiet', args.repo.resolve(), root], check=True)
            if label == 'combined':
                parse.apply(root)
                view.apply(root)
            shutil.rmtree(root / '.git')
            start = counters()
            row = run([args.claude.resolve(), 'plugin', 'test', 'mods/diff/'], root, env)
            end = counters()
            cases = row.pop('cases')
            if row['exit'] or {key: val[0] for key, val in cases.items()} != original['identities']['diff']:
                raise AssertionError('diff outcome drift')
            result[label] = {'cases': len(cases), 'io': {key: end[key] - val for key, val in start.items()}, **row}
    (HERE / 'io.json').write_text(json.dumps(result, indent=2) + '\n')
    print(result)


if __name__ == '__main__':
    main()
