"""Verify reuse after renaming/minifying and capacity boundaries on the same workers."""

import argparse
import json
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

import pilot as p
from collection_check import APPS, HOST, OUT, ROOT, build, lower
from specialized import save


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--python', required=True, type=Path)
    cli.add_argument('--bun', default='bun')
    cli.add_argument('--esbuild', type=Path, default=Path('ozagia/web/node_modules/.bin/esbuild'))
    args = cli.parse_args()
    report = json.loads((OUT / 'report.json').read_bytes())
    result = {}
    for name in ('queue', 'products'):
        source = p.run([args.esbuild.absolute(), '--minify-whitespace', '--minify-identifiers'],
                       (APPS / f'{name}.js').read_bytes()).decode()
        with TemporaryDirectory(dir=ROOT) as tmp:
            root = Path(tmp)
            meta = lower(args.python.absolute(), source, root)
            info, binary = build(root, ROOT / 'cache')
            if info['rebuilt'] or info['pins'] != report[name]['local']['pins']:
                raise AssertionError('changed native identity')
            (root / 'host.mjs').write_text(source + HOST)
            data = b''.join(f'[0,{i},5,[7,7]]\n'.encode() for i in range(4096)) + b'[0,4095,8,[7]]\n[2,5,7,256]\n'
            ref = p.run(['node', root / 'host.mjs'], data)
            p.check('capacity', p.run([binary], data), ref)
            p.check('capacity Bun', p.run([args.bun, root / 'host.mjs'], data), ref)
            over = subprocess.run([binary], input=data + b'[0,4096,0,[]]\n', capture_output=True, check=False, timeout=10)
            if not over.returncode or over.stdout != ref:
                raise AssertionError('capacity guard')
            result[name] = {'graph': meta['graph_sha256'], 'build': info, 'capacity_trace': p.digest(ref),
                            'at_capacity_update': True, 'extra_insert_rejected': True}
    save(OUT / 'variants.json', result)


if __name__ == '__main__':
    main()
