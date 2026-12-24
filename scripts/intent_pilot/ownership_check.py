"""Snapshot-level checks for call ownership and a separately declared host composition."""

import argparse
import json
import subprocess
from pathlib import Path

from bundle_fixtures import HERE, variants
from ozagia.index.js_bundle import discover
from semantic_check import compare
from subpacks import digest


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--binary', type=Path, required=True)
    cli.add_argument('--esbuild', required=True)
    cli.add_argument('--rollup', required=True)
    args = cli.parse_args()
    report = json.loads((HERE / 'results/composition.json').read_text())
    sources = {k: (HERE / f'components/{k}.js').read_bytes() for k in report['digests']}
    if {k: digest(v) for k, v in sources.items()} != report['digests']:
        raise AssertionError('stale composition evidence')
    host = sources['channel-composition']
    shared = sources['window-state']
    shared_build = subprocess.check_output([args.esbuild, '--bundle', '--format=iife', '--minify'],
                                           input=shared, timeout=10)
    shared_unit, = discover(shared_build)
    if shared_unit['dependencies'] != discover(shared)[0]['dependencies']:
        raise AssertionError('shared state dependency drift')
    shared_view = compare(args.binary, shared, shared_unit['source'])
    if not shared_view['same_aperture'] or digest(shared_build) != report['shared_optimized']:
        raise AssertionError('shared state view changed')
    links = compare(args.binary, host, host)['links']
    pager, = [link for link in links if link.get('export') == 'OzmaPager']
    callback, = pager['callbacks']
    factories = {link['site']: link['export'] for link in links if 'export' in link}
    chain = [(factories[link['factory']], link['method']) for link in links
             if link['enclosing'] == callback['target'] and 'factory' in link]
    if (callback['argument'] != 1 or pager['method'] != 'create' or
            chain != [('OzmaWindowState', 'select'), ('OzmaMessageList', 'render')]):
        raise AssertionError(links)
    other = host.replace(b'pagerRoot, show', b'pagerRoot, function () { show(1); }')
    changed = compare(args.binary, host, other)
    if changed['same_aperture'] or any(link['callbacks'] for link in changed['links']
                                       if link.get('export') == 'OzmaPager'):
        raise AssertionError('changed callback retained original owner')
    bundle = variants(args.esbuild, args.rollup)['optimized']
    ownership = {}
    for name in ('message-list', 'pager'):
        found = []
        for unit in discover(bundle):
            result = compare(args.binary, sources[name], unit['source'])
            if result['same_aperture']:
                found.append(result['ownership']['calls'])
        calls, = found
        ownership[name] = calls
    if not ownership['message-list'] or any(c['owner'] != 'local' for c in ownership['message-list']):
        raise AssertionError(ownership['message-list'])
    external = [c for c in ownership['pager'] if c['owner'] == 'external']
    if len(external) != 1:
        raise AssertionError(ownership['pager'])
    mutable = b'function test(a,b){let action=()=>a();action=b;action();}'
    mutated = compare(args.binary, mutable, mutable)['ownership']['calls']
    if not any(c['owner'] == 'unresolved' for c in mutated):
        raise AssertionError('reassigned callee was trusted')
    print(json.dumps({'links': links, 'callback_chain': chain, 'ownership': ownership,
                      'shared_region': {'optimized': digest(shared_build),
                                        'dependencies': shared_unit['dependencies'],
                                        'same_aperture': shared_view['same_aperture']},
                      'changed_owner_rejected': True, 'reassigned_unresolved': True,
                      'source_digests': report['digests'], 'optimized': digest(bundle),
                      'live_access': False}, indent=2))


if __name__ == '__main__':
    main()
