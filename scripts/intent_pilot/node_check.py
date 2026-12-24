"""Replay the recorded stream against the reducer builds and compare graph views."""

import argparse
import json
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

from semantic_check import HERE, compare
from subpacks import digest


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--binary', required=True)
    cli.add_argument('--esbuild', required=True)
    args = cli.parse_args()
    root = HERE / 'node_pilot'
    source = (root / 'reducer.js').read_bytes()
    worker = (root / 'worker.js').read_bytes()
    payload = (root / 'results/workload.jsonl').read_bytes()
    native = subprocess.check_output([root / 'build/node_pilot_rust_worker'], input=payload, timeout=10)
    report = {'worker': digest(worker), 'input': digest(payload), 'output': digest(native),
              'lines': len(native.splitlines()), 'builds': {}}
    with TemporaryDirectory() as temp:
        folder = Path(temp)
        (folder / 'worker.js').write_bytes(worker)
        for name, flags in [('source', []), ('compact', ['--minify-identifiers', '--minify-whitespace']),
                            ('optimized', ['--minify'])]:
            code = subprocess.check_output([args.esbuild, '--platform=node', *flags],
                                           input=source, timeout=10) if flags else source
            (folder / 'reducer.js').write_bytes(code)
            observed = subprocess.check_output(['node', 'worker.js'], cwd=folder, input=payload, timeout=10)
            if observed != native:
                raise AssertionError(f'{name} output mismatch')
            result = compare(args.binary, source, code, host='commonjs')
            if not result['same_aperture']:
                raise AssertionError(f'{name} comparison failed')
            report['builds'][name] = {'digest': digest(code), 'stdout_equal': True,
                                      'same_aperture': result['same_aperture'],
                                      'dom_hints': [e.get('path') for e in result['flow']['facts']['effects']
                                                    if 'dom' in e['categories']]}
            if report['builds'][name]['dom_hints']:
                raise AssertionError('ordinary data treated as DOM')
    controls = []
    for old, new in [(b'row.value', b'row.version'), (b'keys.sort()', b'keys.reverse()'),
                     (b'current.version + 1', b'current.version + 2'),
                     (b'state.rows.delete(key)', b'state.rows.get(key)')]:
        changed = source.replace(old, new)
        if changed == source or compare(args.binary, source, changed, host='commonjs')['same_aperture']:
            raise AssertionError(f'missed reducer change: {old}')
        controls.append(old.decode())
    report['separated'] = controls
    for left, right in [
        (b'"use strict";return this;', b'"use sloppy";return this;'),
        (b'return "a\\nb";', b'return "a\\\\nb";'),
        (b'return -0;', b'return 0;'),
        (b'return 1n;', b'return 1;'),
        (b'var x=a(),y=b();return x;', b'var y=b(),x=a();return x;'),
        (b'if(a)return b;return c;', b'if(!a)return b;return c;'),
        (b'return a?b():c();', b'return a?c():b();'),
        (b'if(a)return b();c();', b'if(a)b();return c();'),
        (b'for(var i=0;i<a;i++)b(i);', b'for(var i=0;i<=a;i++)b(i);'),
    ]:
        snippets = [b'function f(a,b,c){' + part + b'}' for part in (left, right)]
        if compare(args.binary, *snippets)['same_aperture']:
            raise AssertionError((left, right))
    report['additional_negative_pairs'] = 9
    public = b'var exposed=1;require("data");'
    if compare(args.binary, public, public.replace(b'exposed', b'other'))['same_aperture']:
        raise AssertionError('global renamed on inferred host')
    for expression, expected in [(b'document.createElement("input").value', True),
                                 (b'({value:42}).value', False)]:
        snippet = b'function read(){return ' + expression + b';}'
        effects = compare(args.binary, snippet, snippet)['flow']['facts']['effects']
        dom = any(e['kind'] == 'access' and 'dom' in e['categories'] and e.get('path', '').endswith('.value')
                  for e in effects)
        if dom != expected:
            raise AssertionError(effects)
    print(json.dumps(report, indent=2))


if __name__ == '__main__':
    main()
