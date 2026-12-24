"""Negative control: confirm that the unchanged suite reaches a changed function."""

import argparse
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

import parse
from run import REVISION


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--repo', type=Path, required=True)
    cli.add_argument('--claude', type=Path, required=True)
    args = cli.parse_args()
    if subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=args.repo, text=True).strip() != REVISION:
        raise ValueError('unexpected revision')
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        shutil.copytree(args.repo / 'mods/diff', root / 'mods/diff')
        parse.apply(root)
        path = root / parse.TARGET
        path.write_text(path.read_text().replace('  const listed: string[] = []',
                                                "  throw new Error('PARSER_REACHABILITY_CONTROL')"))
        proc = subprocess.run([args.claude.resolve(), 'plugin', 'test', 'mods/diff/'], cwd=root,
                              env={'HOME': tmp, 'TMPDIR': tmp, 'PATH': os.defpath,
                                   'CLAUDE_CODE_ENABLE_FUNCTION_HOOKS': '1',
                                   'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC': '1'},
                              timeout=120, capture_output=True, check=False)
        if proc.returncode != 1 or b'PARSER_REACHABILITY_CONTROL' not in proc.stdout + proc.stderr:
            raise AssertionError('parser mutation did not trigger the expected failure')
        print('Parser reached; intentional error detected by diff tests.')


if __name__ == '__main__':
    main()
