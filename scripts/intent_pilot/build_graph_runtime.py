"""Build the optional local Ocelot Python extension without modifying its checkout."""

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('ocelot', type=Path)
    parser.add_argument('output', type=Path, help='new local directory')
    parser.add_argument('--with-index', action='store_true', help='also build the Rust bundle comparison CLI')
    args = parser.parse_args()
    root = args.output.resolve()
    source = args.ocelot.resolve() / 'runners/dsl'
    if not sys.platform.startswith('linux') or source in root.parents:
        parser.error('use Linux and an output directory outside runners/dsl')
    root.mkdir(exist_ok=False)
    crate = root / 'src-tree'
    crate.mkdir()
    for filename in ('Cargo.toml', 'Cargo.lock', 'build.rs'):
        if (source / filename).is_file():
            shutil.copy2(source / filename, crate)
    shutil.copytree(source / 'src', crate / 'src')
    target = root / 'target'
    subprocess.run(['cargo', 'build', '--offline', '--lib'], cwd=crate,
                   env={**os.environ, 'CARGO_TARGET_DIR': str(target), 'PYO3_PYTHON': sys.executable},
                   check=True)
    package = root / 'py/substrate_rs'
    shutil.copytree(source / 'python/substrate_rs', package,
                    ignore=shutil.ignore_patterns('*.so', '__pycache__', '*.pyc'))
    shutil.copy2(target / 'debug/libsubstrate_rs.so', package / '_native.abi3.so')
    subprocess.run([sys.executable, '-c', 'import substrate_rs; print(substrate_rs.__file__)'],
                   cwd=root / 'py', check=True)
    if args.with_index:
        subprocess.run(['cargo', 'build', '--offline', '--no-default-features', '--bin', 'component_index',
                        '--bin', 'component_aperture', '--bin', 'component_select',
                        '--bin', 'component_transfer', '--bin', 'component_contract',
                        '--bin', 'component_jit_probe'],
                       cwd=crate, env={**os.environ, 'CARGO_TARGET_DIR': str(target)}, check=True)
        print(target / 'debug/component_index')


if __name__ == '__main__':
    main()
