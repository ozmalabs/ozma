"""Offline sub-pack review using Ozagia lexical graphs and Ocelot matching."""

import argparse
import importlib.util
import json
import subprocess
from pathlib import Path

from ozagia.index.js_graph import GRAPH_VERSION, project
from ozagia.index.tag_languages import extractor_fingerprint
from subpacks import COMPONENTS, HERE, digest, match

SCRIPT = '/components/message-list.js'
STYLE = '/components/message-list.css'
PROFILE = 'message-list'


def load_matcher(root):
    spec = importlib.util.spec_from_file_location('component_match', root / 'substrate/component_match.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def through_substrate(graph):
    from substrate_rs import NodePattern, Production, Substrate
    store = Substrate()
    types = {node['id']: node['type'] for node in graph['nodes']}
    rules = {(types[e['src']], e['type'], types[e['tgt']]) for e in graph['edges']}
    for source, relation, target in sorted(rules):
        store.add_production(Production(NodePattern(source, 's'), relation, NodePattern(target, 't')))
    ids = {node['id']: store.add_node(node['type'], node['attrs']) for node in graph['nodes']}
    for edge in graph['edges']:
        store.add_edge(ids[edge['src']], edge['type'], ids[edge['tgt']], edge['attrs'])
    restored = Substrate()
    restored.graph_from_dict(store.graph_to_dict())
    snapshot = restored.graph_to_dict()
    return {k: snapshot[k] for k in ('nodes', 'edges')}


def classify(matcher, manifest, site, approved, resources, index):
    # First check the entire existing package. A structural match cannot
    # rescue a changed stylesheet, unknown scope, or stale reference.
    exact = match(manifest, site, resources)[PROFILE]
    if exact != 'engine':
        return exact
    if SCRIPT not in resources or match(manifest, site, approved)[PROFILE] == 'engine':
        return 'engine'
    if resources.get(STYLE) != approved[STYLE]:
        return 'engine'
    reference = project(approved[SCRIPT])
    if index != index_entry(matcher, manifest, reference):
        return 'engine'
    try:
        observed = project(resources[SCRIPT])
        if (matcher.fingerprint(observed) == index['graph']
                and matcher.equivalent(reference, observed)):
            return 'review-only'
    except ValueError:
        pass
    return 'engine'


def verify_lexical_edges(matcher):
    # Holding all syntax positions fixed makes these comparisons sensitive
    # to binding edges rather than the spelling of local identifiers.
    control = project(b'function view(a,b){ return () => a.value; }')
    alternate = project(b'function view(a,b){ return () => b.value; }')
    if matcher.equivalent(control, alternate):
        raise AssertionError('closure capture changed')
    if not matcher.equivalent(control, project(b'function view(x,y){ return () => x.value; }')):
        raise AssertionError('private rename failed')
    before = project(b'function f(a,b){ a(); b(); }')
    after = project(b'function f(a,b){ b(); a(); }')
    if matcher.equivalent(before, after):
        raise AssertionError('reordered callback bindings')


def index_entry(matcher, manifest, graph):
    return {'pin': manifest['site']['pins'][PROFILE], 'schema': GRAPH_VERSION,
                'extractor': extractor_fingerprint('.js'), 'graph': matcher.fingerprint(graph)}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('ocelot', type=Path)
    cli.add_argument('--native', action='store_true')
    cli.add_argument('--esbuild', help='measure recall on a real minified variant')
    cli.add_argument('--print-index', action='store_true')
    args = cli.parse_args()
    matcher = load_matcher(args.ocelot)
    verify_lexical_edges(matcher)
    manifest = json.loads((HERE / 'subpacks.json').read_text())
    site = json.loads((HERE / 'rust/package.json').read_text())
    approved = {path: (HERE / path[1:]).read_bytes() for path in COMPONENTS}
    raw = approved[SCRIPT]
    reference = project(raw)
    if args.print_index:
        print(json.dumps(index_entry(matcher, manifest, reference), indent=2))
        return
    index = json.loads((HERE / 'graph-index.json').read_text())
    if args.native:
        restored = through_substrate(reference)
        if not matcher.equivalent(reference, restored):
            raise AssertionError('native roundtrip changed graph')
    renamed = raw.replace(b'rowsEl', b'container')
    variants = {
        'exact': (raw, 'offline-candidate'),
        'formatted': (b'// alternate build\n' + raw.replace(b' = ', b'='), 'review-only'),
        'private_rename': (renamed, 'review-only'),
        'row_rename': (raw.replace(b'makeRow(row)', b'makeRow(item)', 1)
                       .replace(b'row.', b'item.'), 'review-only'),
        'field': (raw.replace(b'row.author;', b'row.text;'), 'engine'),
        'sink': (raw.replace(b'.textContent', b'.innerHTML'), 'engine'),
        'lost_binding': (raw.replace(b'rowsEl.scrollTop', b'unknown.scrollTop'), 'engine'),
        'callback': (raw.replace(b'apply();\n        restoreAnchor(anchor);',
                                 b'restoreAnchor(anchor);\n        apply();'), 'engine'),
        'malformed': (raw[:-4], 'engine'),
    }
    outcomes = {}
    for name, (script, expected) in variants.items():
        result = classify(matcher, manifest, site, approved, {**approved, SCRIPT: script}, index)
        if result != expected:
            raise AssertionError((name, expected, result))
        outcomes[name] = result
    for name, resources, entry in [
        ('changed_css', {**approved, SCRIPT: renamed, STYLE: b''}, index),
        ('stale_index', {**approved, SCRIPT: renamed}, {**index, 'extractor': 'old'}),
        ('changed_pin', {**approved, SCRIPT: renamed}, {**index, 'pin': 'unknown'}),
    ]:
        outcomes[name] = classify(matcher, manifest, site, approved, resources, entry)
        if outcomes[name] != 'engine':
            raise AssertionError(name)
    reports = json.loads((HERE / 'results/component-behavior.json').read_text())
    sources = {'original': digest(raw), 'renamed': digest(renamed), 'altered': digest(variants['field'][0])}
    if {report['engine'] for report in reports} != {'chromium', 'firefox'}:
        raise AssertionError('missing browser control')
    if args.esbuild:
        built = subprocess.check_output([args.esbuild, HERE / SCRIPT[1:], '--minify-identifiers',
                                         '--minify-whitespace'])
        if not all(r['minified']['digest'] == digest(built) for r in reports):
            raise AssertionError('different minified build')
        outcomes['esbuild'] = classify(matcher, manifest, site, approved, {**approved, SCRIPT: built}, index)
        if outcomes['esbuild'] != 'review-only' or not all(r['minified']['equivalent_on_fixture'] for r in reports):
            raise AssertionError('minified control lost parity')
        if args.native and not matcher.equivalent(reference, through_substrate(project(built))):
            raise AssertionError('minified graph lost parity after native storage')
    for report in reports:
        checks = report['checks']
        if (not report['ok'] or report['source_digests'] != sources
                or report['steps'] != ['open', 'older', 'events', 'switch_b', 'return_a']
                or not checks['original_renamed_equal'] or not checks['altered_dom_text_differs']
                or not all(checks['anchor_preserved'][k] for k in ('original', 'renamed'))):
            raise AssertionError('stale browser evidence')
    print(json.dumps({'index': index, 'variant': digest(renamed), 'native_roundtrip': args.native,
                          'nodes': len(reference['nodes']), 'edges': len(reference['edges']),
                          'bindings': sum(e['type'] == 'binds_to' for e in reference['edges']),
                          'outcomes': outcomes, 'browser_digests_checked': True,
                          'live_access': False}, indent=2))


if __name__ == '__main__':
    main()
