"""Exercise previously unseen combinations of supported arithmetic and state."""

import argparse
import json
import random
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

import pilot as p
from shared import NODE, OUT, PACK, ROOT
from specialized import save


def module(rng, count):
    declarations = [f'var cell{i}={rng.randrange(400)};' for i in range(count)]
    effects = []
    for i in range(count):
        left, right = rng.sample(['x', 'y'], 2)
        term = f'product({left},{right})'
        if i:
            term = f'cell{rng.randrange(i)} {rng.choice("+-")} {term}'
        effects.append(f'cell{i}=cell{i} {rng.choice("+-")} ({term});')
    return '\n'.join([*declarations, 'function product(a,b){return a*b;}', 'function step(x,y){',
                      *effects, 'return ' + '+'.join(f'cell{i}' for i in range(count)) + ';}'])


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--python', type=Path, required=True)
    cli.add_argument('--seed', type=int, default=917349)
    args = cli.parse_args()
    rng = random.Random(args.seed)
    catalog = json.loads((OUT / 'report.json').read_bytes())
    kernel, = set(catalog['local_catalog']['meter']['pins']) - {'main'}
    cases = []
    with TemporaryDirectory(dir=ROOT) as tmp:
        root = Path(tmp)
        for index in range(12):
            fields = 1 + index % 5
            source = module(rng, fields)
            graph = p.graph(args.python.absolute(), source)
            save(root / 'graph.json', graph)
            folder = root / str(index)
            meta = json.loads(p.run([p.GEN, root / 'graph.json', folder, '--shared']))
            if len(meta['catalog']['states']) != fields:
                raise AssertionError('state field loss')
            build = json.loads(p.run([PACK, folder, ROOT / 'catalog']))
            if kernel not in build['reused'] or build['pins'][kernel] != catalog['local_catalog']['meter']['pins'][kernel]:
                raise AssertionError('kernel reuse lost')
            (folder / 'app.mjs').write_text(source + '\nexport {step};')
            (folder / 'reference.mjs').write_text(NODE)
            data = ''.join(f'[{rng.randint(-4, 4)},{rng.randint(-4, 4)}]\n' for _ in range(128)).encode()
            expected = p.run(['node', folder / 'reference.mjs'], data)
            p.check('generated combination', p.run([build['binary'], '--batch'], data), expected)
            cases.append({'fields': fields, 'source': source, 'output': p.digest(expected), 'pins': build['pins']})
        edge = next(e for e in graph['edges'] if e['type'] == 'binds_to')
        graph['edges'].remove(edge)
        save(root / 'graph.json', graph)
        result = subprocess.run([p.GEN, root / 'graph.json', root / 'broken', '--shared'], capture_output=True,
                                check=False, timeout=10)
        if result.returncode != 1 or (root / 'broken').exists():
            raise AssertionError('incomplete bindings')
    save(OUT / 'holdout.json', {'seed': args.seed, 'cases': cases, 'inputs_per_case': 128,
                               'missing_binding': result.stderr.decode().strip()})
    print('exact cases', len(cases))


if __name__ == '__main__':
    main()
