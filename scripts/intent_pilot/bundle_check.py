"""Review components inside known fixture builds without executing the candidates."""

import argparse
import json
import subprocess
from pathlib import Path

from bundle_fixtures import HERE, LIST, PAGER, originals, variants
from graph_check import load_matcher, through_substrate
from ozagia.index.js_bindings import parse
from ozagia.index.js_bundle import discover
from ozagia.index.js_graph import GRAPH_VERSION, project
from ozagia.index.js_strict import strict_projection
from ozagia.index.tag_languages import extractor_fingerprint
from subpacks import digest, match

CSS = '/components/message-list.css'
SCRIPT = '/components/message-list.js'
MAX_CANDIDATES = 32


class RustIndex:
    """JSON transport for the offline Rust comparison experiment."""

    def __init__(self, binary):
        self.binary = binary.resolve()
        self.entries = []

    def register(self, name, graph, dependencies):
        self.entries.append({'name': name, 'graph': graph, 'dependencies': dependencies})

    def query(self, queries, dependencies=None, changes=None):
        request = {'entries': self.entries, 'queries': queries,
                   'dependencies': dependencies or {}, 'changes': changes or []}
        raw = subprocess.check_output([self.binary], input=json.dumps(request).encode(), timeout=30)
        return json.loads(raw)


def reference(matcher, catalog, native):
    scripts = originals()
    sidecar = json.loads((HERE / 'subpacks.json').read_text())
    site = json.loads((HERE / 'rust/package.json').read_text())
    assets = {SCRIPT: scripts[LIST], CSS: (HERE / CSS[1:]).read_bytes()}
    if match(sidecar, site, assets)[LIST] != 'offline-candidate':
        raise ValueError('list pin is not current')
    pins = {}
    for name, raw in scripts.items():
        candidates = discover(raw)
        if len(candidates) != 1:
            raise ValueError(f'expected one standalone component: {name}')
        unit = candidates[0]
        deps = sorted(unit['dependencies'])
        if 'window' not in deps or 'document' not in deps:
            raise ValueError(f'missing fixture dependencies: {name}: {deps}')
        if not set(deps) <= {'window', 'document', 'Math', 'String'}:
            raise ValueError(f'unreviewed dependencies: {name}: {deps}')
        graph = project(raw)
        if native:
            restored = through_substrate(graph)
            if not matcher.equivalent(graph, restored):
                raise AssertionError('reference graph lost information')
            graph = restored
        catalog.register(name, graph, deps)
        pins[name] = {'source': digest(raw), 'dependencies': deps, 'graph': matcher.fingerprint(graph)}
    return {'schema': GRAPH_VERSION, 'extractor': extractor_fingerprint('.js'),
            'scope': sidecar['site']['identity'], 'binding': sidecar['site']['binding'],
            'list_pin': sidecar['site']['pins'][LIST], 'components': pins}


def scan(raw, catalog):
    """Only unique graph hits without a shadowed dependency reach review."""
    from ozagia.index.js_context import shadowed
    units = discover(raw)
    if len(units) > MAX_CANDIDATES:
        raise ValueError('component budget exceeded')
    # Even a *different* implementation can overwrite the same public export.
    # Only support a single direct assignment for these two known globals.
    public = {LIST: b'OzmaMessageList', PAGER: b'OzmaPager'}
    writes = {name: [] for name in public}
    root = parse(raw).root_node
    pending = [root]
    while pending:
        node = pending.pop()
        if node.type in ('assignment_expression', 'augmented_assignment_expression'):
            left = node.child_by_field_name('left')
            if left is not None and left.type in ('member_expression', 'subscript_expression'):
                prop = left.child_by_field_name('property') or left.child_by_field_name('index')
                if prop is not None:
                    for name, key in public.items():
                        if prop.text.strip(b'\'"') == key:
                            writes[name].append(node.start_byte)
        pending.extend(node.named_children)
    hits = {}
    blocked = set()
    spans = []
    queries = []
    for unit in units:
        start, end = unit['start'], unit['end']
        fragment = raw[start:end]
        if not (0 <= start < end <= len(raw)) or unit['source'] not in (fragment, fragment + b';'):
            raise ValueError('unverified source span')
        try:
            graph = project(unit['source'])
        except ValueError:
            continue
        deps = unit['dependencies']
        spans.append((start, end, fragment, deps, False))
        queries.append({'graph': graph, 'dependencies': deps})
        inherited = strict_projection(root, start, end)
        if inherited is not None:
            spans.append((start, end, fragment, deps, True))
            queries.append({'graph': project(inherited), 'dependencies': deps})
    answers = catalog.query(queries)['matches']
    for name, (start, end, fragment, deps, inherited) in zip(answers, spans, strict=True):
        if name is None:
            continue
        try:
            unsafe = shadowed(raw, start, end, deps)
        except ValueError:
            blocked.add(name)
            continue
        if name in hits or unsafe or len(writes[name]) != 1 or not start <= writes[name][0] < end:
            blocked.add(name)
            continue
        hits[name] = {'span': [start, end], 'digest': digest(fragment), 'inherited_strict': inherited}
    return {'digest': digest(raw), 'candidates': len(units), 'blocked': sorted(blocked),
            'review_only': {name: entry for name, entry in hits.items() if name not in blocked}}


def scale_control(catalog):
    """Many decoys, one list. No browser or execution of generated source."""
    rows = originals()[LIST]
    cases = []
    for count in (1, 8, 24):
        decoys = [rows.replace(b'row.author;', f'row.other{i};'.encode())
                  .replace(b'OzmaMessageList', f'UnrelatedList{i}'.encode()) for i in range(count)]
        decoys.insert(count // 2, rows)
        raw = b'\n'.join(decoys)
        report = scan(raw, catalog)
        hits = report['review_only']
        if set(hits) != {LIST}:
            raise AssertionError(f'expected one match among {count} decoys')
        start, end = hits[LIST]['span']
        if raw[start:end].strip() != rows.strip() or report['candidates'] != count + 1:
            raise AssertionError('wrong component span or missed decoys')
        cases.append({'bytes': len(raw), 'decoys': count, 'matches': 1, 'start': start})
    return cases


def static_controls(catalog):
    rows = originals()[LIST]
    rejected = {
        'late_lexical': b'(function(){\n' + rows + b'\nconst document = {};\n})();',
        'incomplete': rows[:-15],
        'string_literal': b'const inert = ' + json.dumps(rows.decode()).encode() + b';',
        'unknown_receiver': rows.replace(b'})(window)', b'})(somethingElse)'),
        'lost_strict': rows.replace(b'"use strict";', b''),
        'budget': rows * (MAX_CANDIDATES + 1),
    }
    reasons = {}
    for label, source in rejected.items():
        try:
            result = scan(source, catalog)
        except ValueError:
            reasons[label] = 'rejected'
            continue
        if result['review_only']:
            raise AssertionError(f'unsafe candidate: {label}')
        reasons[label] = 'abstained'
    return reasons


def check_index(catalog):
    """Reject a graph collision in name space and an incomplete dependency set."""
    first, second = catalog.entries
    control = {'graph': first['graph'], 'dependencies': first['dependencies']}
    other = {'graph': second['graph'], 'dependencies': second['dependencies']}
    missing = {**control, 'dependencies': first['dependencies'][:-1]}
    duplicate = RustIndex(catalog.binary)
    duplicate.entries = [first, second, {**first, 'name': 'another-list'}]
    if duplicate.query([control, other, missing])['matches'] != [None, PAGER, None]:
        raise AssertionError('ambiguous catalog accepted')
    if catalog.query([missing, control, other])['matches'] != [None, LIST, PAGER]:
        raise AssertionError('incomplete dependencies accepted')


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('ocelot', type=Path)
    cli.add_argument('--esbuild', type=Path, required=True)
    cli.add_argument('--rollup', type=Path, required=True)
    cli.add_argument('--index-bin', type=Path, required=True)
    cli.add_argument('--print-index', action='store_true')
    cli.add_argument('--native', action='store_true')
    args = cli.parse_args()
    matcher = load_matcher(args.ocelot)
    catalog = RustIndex(args.index_bin)
    expected = reference(matcher, catalog, args.native)
    if args.print_index:
        print(json.dumps(expected, sort_keys=True, indent=2))
        return
    if expected != json.loads((HERE / 'bundle-index.json').read_text()):
        raise ValueError('stale component index; require independent review')
    check_index(catalog)
    evidence = json.loads((HERE / 'results/bundle-behavior.json').read_text())
    for tool in ('esbuild', 'rollup'):
        version = subprocess.check_output([getattr(args, tool).resolve(), '--version'], text=True).strip()
        if evidence[tool] != version:
            raise ValueError(f'changed {tool} version')
    builds = variants(args.esbuild, args.rollup)
    results = {}
    for name, source in builds.items():
        result = scan(source, catalog)
        hits = set(result['review_only'])
        required = {LIST, PAGER}
        if name in ('changed_field', 'shadowed', 'shadow_after', 'duplicate', 'overwrite'):
            required = {PAGER}
        if name == 'shared_shadow':
            required = set()
        if name != 'optimized' and hits != required:
            raise AssertionError((name, required, result))
        for engine in ('firefox', 'chromium'):
            observed = evidence[engine]['builds'][name]
            if (not evidence[engine]['pager']['ok'] or observed['digest'] != result['digest']
                    or not observed['pager_equal']
                    or observed['list_equal'] != (name != 'changed_field')):
                raise ValueError(f'{engine}: stale behavior evidence for {name}')
        results[name] = result
    deps = {k: v['dependencies'] for k, v in expected['components'].items()}
    deps[LIST] = [*deps[LIST], CSS]
    deps['channel-view'] = [LIST, PAGER]
    changes = ['document', CSS]
    result = catalog.query([], deps, [[key] for key in changes])
    invalidation = dict(zip(changes, result['affected'], strict=True))
    if (set(invalidation[CSS]) != {CSS, LIST, 'channel-view'} or
            set(invalidation['document']) != {'document', LIST, PAGER, 'channel-view'}):
        raise AssertionError(invalidation)
    print(json.dumps({'builds': results, 'invalidation': invalidation, 'native': args.native,
                      'decoy_controls': scale_control(catalog),
                      'static_controls': static_controls(catalog),
                      'live_access': False}, indent=2, sort_keys=True))


if __name__ == '__main__':
    main()
