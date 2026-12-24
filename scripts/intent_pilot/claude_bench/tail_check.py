"""Run the existing native parity workload with the linear TS variant."""

import argparse
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import tail

HERE = Path(__file__).resolve().parent


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', type=Path, required=True)
    parser.add_argument('--bun', type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        dest = Path(tmp)
        layout = Path('mods/diff/hooks/views/layout')
        shutil.copytree(args.repo / layout, dest / layout)
        tail.apply(dest)
        subprocess.run([sys.executable, HERE / 'kernel/bench.py', '--ts-source', dest / tail.TARGET,
                        '--bun', args.bun, '--output', HERE / 'tail-check.json'], check=True)


if __name__ == '__main__':
    main()
