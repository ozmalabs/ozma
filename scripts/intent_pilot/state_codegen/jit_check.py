"""Run bounded expressions through the existing Ocelot JIT in an isolated CLI."""

import argparse
import json
import subprocess
from itertools import product
from pathlib import Path

from ozagia.index.js_graph import aperture_input

HERE = Path(__file__).resolve().parent


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--binary', required=True)
    cli.add_argument('--ranges', action='store_true')
    args = cli.parse_args()
    cases = []
    for source, values, expected in [('(base + 2) * (3 - rate)', {'base': 4, 'rate': 5}, -12),
                                     ('-(2 * 3)', {}, -6), ('(2 + 3) * 4', {}, 20)]:
        cases.append((aperture_input(f'const result={source};'.encode()), values, expected))
    invoice = aperture_input((HERE.parent / 'generated_pilot/js/invoice.js').read_bytes())
    params = [n['id'] for n in invoice['nodes'] if n['type'] == 'identifier' and n['attrs']['field'] == 'pattern']
    for order in [(99, 3, 7), (1500, 100, 250), (3, 7, 21)]:
        cases.append((invoice, {f'slot:{k}': v for k, v in zip(params, order, strict=True)},
                      order[0] * order[1] - order[2]))
    reports = []
    for g, values, expected in cases:
        request = {'graph': g, 'args': values}
        if args.ranges:
            request['ranges'] = {name: [-1000000, 1000000] for name in values}
        raw = json.dumps(request).encode()
        report = json.loads(subprocess.check_output([args.binary], input=raw, timeout=10))
        if report['jit']['result'] != expected or not report['jit']['matches_interpreter']:
            raise AssertionError(report)
        reports.append(report)
    rejected = []
    for source in ['a / 2', '2.5 + 1', 'a+b+c+d+e+f']:
        g = aperture_input(f'const result={source};'.encode())
        proc = subprocess.run([args.binary], input=json.dumps({'graph': g}).encode(),
                              capture_output=True, check=False, timeout=10)
        if proc.returncode != 1 or proc.stdout:
            raise AssertionError(source)
        rejected.append(proc.stderr.decode().strip())
    if args.ranges:
        # The original reducer guard exposes a JS-safe integer domain. Replay
        # that interval, including the endpoint that invalidates a +1 rewrite.
        constraints = json.loads((HERE / 'results/contract.json').read_text())['constraints']
        bounds = constraints['safe_integer']
        step = constraints['state']['sequence_rule']['step']
        for expression, high, accept in [('x*1', bounds['max'], True),
                                          (f'x+{step}', bounds['max'], False),
                                          (f'x+{step}', bounds['max'] - step, True)]:
            g = aperture_input(f'const result={expression};'.encode())
            raw = json.dumps({'graph': g, 'args': {'x': high}, 'ranges': {'x': [bounds['min'], high]}}).encode()
            proc = subprocess.run([args.binary], input=raw, capture_output=True, check=False, timeout=10)
            if accept:
                report = json.loads(proc.stdout)
                if proc.returncode or not report['range_verification']['safe'] or report['jit']['result'] != bounds['max']:
                    raise AssertionError(expression)
                reports.append(report)
            elif proc.returncode != 1 or proc.stdout:
                raise AssertionError('full input domain cannot be incremented')
            else:
                rejected.append(proc.stderr.decode().strip())
        for expression, value, bounds in [('x+1', 10, [0, 9]), ('x+1', 1, [0, 9007199254740991]),
                                          ('(x*2)-x', 2, [0, 9007199254740991]), ('x+1', 0, [2, -2])]:
            g = aperture_input(f'const result={expression};'.encode())
            raw = json.dumps({'graph': g, 'args': {'x': value}, 'ranges': {'x': bounds}}).encode()
            proc = subprocess.run([args.binary], input=raw, capture_output=True, check=False, timeout=10)
            if proc.returncode != 1 or proc.stdout:
                raise AssertionError(expression)
            rejected.append(proc.stderr.decode().strip())
    result = {'reports': reports, 'rejected': rejected}
    if args.ranges:
        # Independent finite oracle for a sign-changing interval product.
        g = aperture_input(b'const result=(x-1)*(y+2);')
        intervals = []
        values = []
        for x, y in product(range(-3, 5), range(-4, 4)):
            request = {'graph': g, 'args': {'x': x, 'y': y}, 'ranges': {'x': [-3, 4], 'y': [-4, 3]}}
            out = json.loads(subprocess.check_output([args.binary], input=json.dumps(request).encode(), timeout=10))
            if out['jit']['result'] != (x - 1) * (y + 2):
                raise AssertionError((x, y))
            intervals.append(out['range_verification']['root_interval'])
            values.append(out['jit']['result'])
        if any(interval != [min(values), max(values)] for interval in intervals):
            raise AssertionError('incorrect interval hull')
        result['enumerated'] = {'cases': len(values), 'interval': intervals[0]}
        browser = HERE.parent / 'browser_generated/results'
        inputs = json.loads((browser / 'inputs.json').read_bytes())
        result['browser'] = {}
        for file, sign in [('graph.json', 1), ('changed_graph.json', -1)]:
            g = json.loads((browser / file).read_bytes())
            slots = [f"slot:{n['id']}" for n in g['nodes'] if n['attrs']['field'] == 'pattern']
            samples = []
            for offset, count, total in inputs:
                values = dict(zip(slots, [offset, count, total], strict=True))
                request = {'graph': g, 'args': values, 'ranges': {k: [v, v] for k, v in values.items()}}
                out = json.loads(subprocess.check_output([args.binary], input=json.dumps(request).encode(), timeout=10))
                expected = total - (offset + sign * count)
                if out['jit']['result'] != expected or out['range_verification']['root_interval'] != [expected, expected]:
                    raise AssertionError((file, values))
                samples.append(expected)
            result['browser'][file] = samples
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
