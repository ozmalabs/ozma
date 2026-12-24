"""Compare ordered views of the same component graphs against browser evidence."""

import argparse
import json
import subprocess
from pathlib import Path

from bundle_fixtures import HERE, originals, variants
from ozagia.index.js_bundle import discover
from ozagia.index.js_context import shadowed
from ozagia.index.js_graph import aperture_input, project
from subpacks import digest


def compare(binary, left, right, *, host=None):
    request = {'reference': aperture_input(left), 'candidate': aperture_input(right)}
    if host is not None:
        request['host'] = host
    data = json.dumps(request).encode()
    return json.loads(subprocess.check_output([binary], input=data, timeout=15))


def differences(a, b, path=()):
    if a == b:
        return
    if isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            yield path, len(a), len(b)
        for i, (left, right) in enumerate(zip(a, b)):
            yield from differences(left, right, (*path, i))
    else:
        yield path, str(a)[:60], str(b)[:60]


def check_graph_contract(binary):
    source = b'function f(a){return a.x;}'
    original = aperture_input(source)
    view_only = {'start', 'end', 'field', 'ordered', 'named', 'symbol'}
    stripped = {'nodes': [{**n, 'attrs': {k: v for k, v in n['attrs'].items() if k not in view_only}}
                          for n in original['nodes']], 'edges': original['edges']}
    if stripped != project(source):
        raise AssertionError('aperture changed the underlying graph')
    for case in ('binding', 'ordinal', 'schema'):
        changed = aperture_input(source)
        if case == 'binding':
            changed['edges'] = [e for e in changed['edges'] if e['type'] != 'binds_to']
        elif case == 'ordinal':
            changed['edges'][0]['attrs']['ordinal'] = 999
        else:
            changed['nodes'][0]['attrs']['schema'] = 'unknown'
        data = json.dumps({'reference': original, 'candidate': changed}).encode()
        result = subprocess.run([binary], input=data, capture_output=True, timeout=5, check=False)
        if result.returncode != 1 or result.stdout:
            raise AssertionError(f'bad graph did not fail cleanly: {case}')


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--binary', type=Path, required=True)
    cli.add_argument('--esbuild', required=True)
    cli.add_argument('--rollup', required=True)
    cli.add_argument('--debug', action='store_true')
    args = cli.parse_args()
    check_graph_contract(args.binary)
    sources = originals()
    sources['disclosure'] = (HERE / 'components/disclosure.js').read_bytes()
    builds = variants(args.esbuild, args.rollup)
    optimized = builds['optimized']
    third = subprocess.check_output([args.esbuild, HERE / 'components/disclosure.js',
                                     '--minify', '--bundle', '--format=iife'])
    browser = json.loads((HERE / 'results/bundle-behavior.json').read_text())
    if subprocess.check_output([args.esbuild, '--version'], text=True).strip() != browser['esbuild']:
        raise ValueError('esbuild version differs from browser evidence')
    syntax_results = json.loads((HERE / 'results/bundle-check.json').read_text())['builds']['optimized']
    if syntax_results['digest'] != digest(optimized) or syntax_results['review_only']:
        raise ValueError('expected the recorded structural miss')
    independent = json.loads((HERE / 'results/disclosure.json').read_text())
    if not independent['ok'] or independent['variants']['minified_bundle']['digest'] != digest(third):
        raise ValueError('stale disclosure evidence')
    for engine in ('firefox', 'chromium'):
        if independent['engines'][engine]['observable_boolean_calls'] != {'original': 1, 'minified_bundle': 0}:
            raise AssertionError('expected global-call residual')
        build = browser[engine]['builds']['optimized']
        if build['digest'] != digest(optimized) or not (build['list_equal'] and build['pager_equal']):
            raise ValueError('stale bundle evidence')
    index = json.loads((HERE / 'bundle-index.json').read_text())
    results = {}
    matched_spans = set()
    for name, source in sources.items():
        bundle = third if name == 'disclosure' else optimized
        pinned = (independent['variants']['original']['digest'] if name == 'disclosure' else
                  index['components'][name]['source'])
        if digest(source) != pinned:
            raise ValueError(f'{name} source drift')
        root = aperture_input(source)['nodes'][0]['attrs']
        if any(root[k] != index[k] for k in ('schema', 'extractor')):
            raise ValueError('stale graph index')
        expected = discover(source)[0]['dependencies']
        candidates = []
        for unit in discover(bundle):
            if unit['dependencies'] != expected:
                candidates.append({'span': [unit['start'], unit['end']], 'ordered_view_equal': False,
                                   'reason': 'dependency change', 'required': expected,
                                   'observed': unit['dependencies']})
                continue
            if shadowed(bundle, unit['start'], unit['end'], expected):
                continue
            variant = unit['source']
            answer = compare(args.binary, source, variant)
            flow = answer['flow']
            if any(flag['reason'] == 'string_callback' for flag in flow['facts']['dynamic']):
                raise AssertionError('listener event name misread as a callback')
            if args.debug:
                print(name, unit['start'], list(differences(answer['reference_view'], answer['candidate_view']))[:6])
            candidates.append({'span': [unit['start'], unit['end']],
                               'component_bytes': digest(variant),
                               'dependency_names': expected,
                               'syntax_equal': project(source) == project(variant),
                               'ordered_view_equal': answer['same_aperture'],
                               'flow': {'counts': flow['counts'], 'flags': flow['facts']['dynamic'],
                                        'unsupported': flow['facts']['unsupported']}
                               if answer['same_aperture'] else None})
        matches = [c for c in candidates if c['ordered_view_equal']]
        if name != 'disclosure':
            if len(candidates) != 2 or len(matches) != 1 or matches[0]['syntax_equal']:
                raise AssertionError(f'{name}: expected a unique semantic-only candidate')
            matched_spans.add(tuple(matches[0]['span']))
        elif matches or not candidates or candidates[0].get('reason') != 'dependency change':
            raise AssertionError('unreviewed Boolean dependency change')
        results[name] = {'source': digest(source), 'bundle': digest(bundle), 'candidates': candidates}
    if len(matched_spans) != 2:
        raise AssertionError('component aliasing')
    # The semantic aperture must not rescue a context rejection.
    for variant in ('shadowed', 'shared_shadow', 'shadow_after'):
        raw = builds[variant]
        units = [u for u in discover(raw) if project(u['source']) == project(sources['message-list'])]
        if len(units) != 1 or not shadowed(raw, units[0]['start'], units[0]['end'], units[0]['dependencies']):
            raise AssertionError(f'missing existing scope rejection: {variant}')
    # Independent compiler probes on unseen API-neutral snippets. Apply the
    # same comparison without per-snippet rewrites or component names.
    transfer = {}
    for label, body in {
            'report': 'root.setAttribute("role","status");root.textContent=value;return root;',
            'conditional': 'if(value){root.focus();root.select();}',
            'early_exit': 'if(!value)return;root.focus();root.select();',
            'control': 'if(value){root.focus();}else{root.blur();}',
    }.items():
        snippet = ('(function(g){function update(root,value){' + body + '}'
                   'g.example={update:update};})(window);').encode()
        minimized = subprocess.check_output([args.esbuild, '--minify', '--bundle', '--format=iife'],
                                            input=snippet, timeout=10)
        found = discover(minimized)
        if len(found) != 1:
            raise AssertionError('missing transfer probe')
        output = compare(args.binary, snippet, found[0]['source'])
        transfer[label] = {'same_view': output['same_aperture'], 'compiled': minimized.decode().strip()}
        if not output['same_aperture']:
            raise AssertionError(f'compiler control no longer matches: {label}')
    # Compare directed mutations of the actual optimized bytes, not only tiny
    # examples. Keep module boundaries and dependency context unchanged.
    mutations = []
    for old, new in [(b'.textContent=', b'.innerHTML='), (b'.author;', b'.text;'),
                     (b'"Pagination"', b'"Tabs"'), (b'"click"', b'"focus"')]:
        mutated = optimized.replace(old, new)
        if mutated == optimized:
            raise AssertionError(f'stale optimized mutation: {old}')
        before = discover(optimized)
        after = discover(mutated)
        for a, b in zip(before, after, strict=True):
            if a['source'] != b['source'] and compare(args.binary, a['source'], b['source'])['same_aperture']:
                raise AssertionError(f'missed optimized mutation: {old}')
        mutations.append([old.decode(), new.decode()])
    controls = {
        'guard_direction': ('if(a) b();', 'if(!a) b();'),
        'callback_order': ('a();b();', 'b();a();'),
        'receiver': ('a.textContent=b;', 'a.innerHTML=b;'),
        'storage': ('a();', 'localStorage.clear();a();'),
        'exception': ('a();b();', 'a();throw b;'),
        'network': ('a();', 'fetch(a);'),
        'value_used': ('return a&&b();', 'return a||b();'),
        'equality': ('if(a===b)c();', 'if(a==b)c();'),
        'captured_binding': ('return ()=>a;', 'return ()=>b;'),
        'mutated_const': ('const x=a;x=b;', 'let x=a;x=b;'),
        'guarded_assignment': ('a&&(b=1);', 'a||(b=1);'),
        'storage_order': ('localStorage.clear();a();', 'a();localStorage.clear();'),
        'callback_target': ('a.addEventListener("click",b);', 'a.addEventListener("click",c);'),
        'return_value': ('return a(),b();', 'return b(),a();'),
        'throw_order': ('throw a();', 'a();throw b();'),
        'return_short_circuit': ('return a&&b();', 'if(a)b();'),
        'argument_sequence': ('a((b(),c()));', 'a(b(),c());'),
        'storage_property': ('a.setItem("x",b);', 'a.setItem("y",b);'),
        'shadow_capture': ('return (b)=>a;', 'return (b)=>b;'),
        'branch_order': ('if(a)b();else c();', 'if(a)c();else b();'),
        'strict_directive': ('"use strict";a();', '("use strict");a();'),
        'closure_write': ('const x=a;return ()=>{x=b;};', 'let x=a;return ()=>{x=b;};'),
        'read_order': ('a.x;b.y;', 'b.y;a.x;'),
        'return_guard': ('if(a)return; b();', 'if(a)return false; b();'),
        'ternary_arms': ('if(a)b();else c();', 'a?c():b();'),
        'ternary_value': ('return a?b():c();', 'a?b():c();'),
        'closure_identity': ('const x=a;return ()=>x;', 'const x=a;return ()=>b;'),
        'loop_direction': ('for(const x of a)b(x);', 'for(const x in a)b(x);'),
        'getter_order': ('return a.x,b.y;', 'return b.y,a.x;'),
        'callback_registration': ('a.addEventListener("click",b);c();', 'c();a.addEventListener("click",b);'),
    }
    for label, pair in controls.items():
        left, right = [f'function f(a,b,c){{{body}}}'.encode() for body in pair]
        if compare(args.binary, left, right)['same_aperture']:
            raise AssertionError(f'unsafe collapse: {label}')
    positive = {
        'sequence': ('a();b();return c;', 'return a(),b(),c;'),
        'unused_condition': ('if(a){b();}', 'a&&b();'),
        'guard_exit': ('if(a)return;b();c();', 'a||(b(),c());'),
        'unchanged_local': ('const x=a;return x;', 'let y=a;return y;'),
        'typed_comparison': ('if(typeof a==="function"){a();}', 'typeof a=="function"&&a();'),
        'ternary_effect': ('if(a)b();else c();', 'a?b():c();'),
        'loop_block': ('for(const x of a){b(x);}', 'for(let y of a)b(y);'),
        'captured_read': ('const x=a;return ()=>x.value;', 'let y=a;return ()=>y.value;'),
    }
    for label, pair in positive.items():
        left, right = [f'function f(a,b,c){{{body}}}'.encode() for body in pair]
        if not compare(args.binary, left, right)['same_aperture']:
            raise AssertionError(f'lost equivalent control: {label}')
    # Exercise the same rewrites independently of the two bundled examples.
    # An inverted condition or reordered callbacks must leave a residual.
    metamorphic = 0
    for cond in ('a', '!a', 'a.value', 'a > 0', 'a || b', 'a && b'):
        for op, negate in [('&&', ''), ('||', '!')]:
            left = f'function f(a,b,c){{if({negate}({cond})){{b();c();}}}}'.encode()
            for test_op, effects, should_match in [(op, 'b(),c()', True),
                                                   (op, 'c(),b()', False),
                                                   ('||' if op == '&&' else '&&', 'b(),c()', False)]:
                right = f'function f(a,b,c){{({cond}){test_op}({effects});}}'.encode()
                if compare(args.binary, left, right)['same_aperture'] != should_match:
                    raise AssertionError((left, right))
                metamorphic += 1
    if not args.debug:
        print(json.dumps({'components': results, 'separated': list(controls), 'guard_cases': metamorphic,
                          'optimized_mutations': mutations,
                          'transfer': transfer,
                          'equivalent_controls': list(positive), 'live_access': False}, indent=2))


if __name__ == '__main__':
    main()
