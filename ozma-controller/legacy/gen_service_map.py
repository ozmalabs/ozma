#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Derive the capability -> main.py service objects map (plan node B6).

    gen_service_map.py --controller-dir controller --capability-map tools/controller_migration/capability_map.py \\
        --capabilities capabilities [--out legacy/service_map.generated.json] [--check legacy/split_services.json]

Candidates, per capability:

1. every ``<variable> = <Class>(...)`` in ``controller/main.py`` whose class
   main.py imports with ``from <module> import <Class>``;
2. the owner of ``<module>`` in A3's ``MODULE_TABLE``
   (``tools/controller_migration/capability_map.py``);
3. the ``build_app`` keyword main.py passes the object as, and the 503
   message ``api.py`` answers when that keyword is ``None`` (``if <kw> is
   None: raise HTTPException(503, "...")``), which a stand-in answers;
4. whether the constructor takes ``data_dir`` (the storage lease the
   stand-in substitutes), and whether main.py starts it;
5. the ``capabilities/<id>/overrides.json`` notes that name the module or
   variable, as evidence for the review.

``--check`` compares the reviewed table ``split_services.json`` with the
candidates: every entry must be a candidate with the same module, symbol,
variable, build_app keyword and message, and every candidate of a listed
capability must be either ``switchable`` or ``retained``. Exit status 1 on
any disagreement, so a main.py change that adds a service to a split-out
capability cannot go unnoticed.
"""
import argparse
import ast
import importlib.util
import json
import sys
from pathlib import Path


def load_module_table(path):
    spec = importlib.util.spec_from_file_location('capability_map', path)
    mod = importlib.util.module_from_spec(spec)
    sys.modules['capability_map'] = mod
    spec.loader.exec_module(mod)
    return mod.MODULE_TABLE


def main_py_services(main_py):
    tree = ast.parse(main_py.read_text())
    imports = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
            for a in node.names:
                imports[a.asname or a.name] = node.module
    found = {}
    build_app = {}
    started = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and isinstance(node.value, ast.Call) and isinstance(node.value.func, ast.Name):
            cls = node.value.func.id
            if cls in imports and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
                var = node.targets[0].id
                found.setdefault(var, {
                    'variable': var, 'symbol': cls, 'module': imports[cls], 'line': node.lineno,
                    'data_dir': any(k.arg == 'data_dir' for k in node.value.keywords),
                })
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == 'build_app':
            for k in node.keywords:
                if isinstance(k.value, ast.Name):
                    build_app[k.value.id] = k.arg
        if isinstance(node, ast.Await) and isinstance(node.value, ast.Call):
            f = node.value.func
            if isinstance(f, ast.Attribute) and f.attr == 'start' and isinstance(f.value, ast.Name):
                started.add(f.value.id)
    for var, s in found.items():
        s['build_app'] = build_app.get(var)
        s['started'] = var in started
    return found


def api_guards(api_py):
    """build_app keyword -> the 503 detail answered when it is None."""
    tree = ast.parse(api_py.read_text())
    out = {}
    for node in ast.walk(tree):
        if not isinstance(node, ast.If):
            continue
        t = node.test
        if not (isinstance(t, ast.Compare) and isinstance(t.left, ast.Name) and len(t.ops) == 1
                and isinstance(t.ops[0], ast.Is) and isinstance(t.comparators[0], ast.Constant)
                and t.comparators[0].value is None):
            continue
        for stmt in node.body:
            if (isinstance(stmt, ast.Raise) and isinstance(stmt.exc, ast.Call)
                    and getattr(stmt.exc.func, 'id', None) == 'HTTPException' and len(stmt.exc.args) >= 2
                    and isinstance(stmt.exc.args[0], ast.Constant) and stmt.exc.args[0].value == 503
                    and isinstance(stmt.exc.args[1], ast.Constant)):
                out.setdefault(t.left.id, stmt.exc.args[1].value)
    return out


def generate(controller, table_path, capabilities):
    table = load_module_table(table_path)
    services = main_py_services(controller / 'main.py')
    guards = api_guards(controller / 'api.py')
    out = {}
    for s in services.values():
        owner = table.get(s['module'].split('.')[0], (None, ''))[0]
        if owner in (None, 'core'):
            continue
        s['capability'] = owner
        s['unavailable'] = guards.get(s['build_app']) if s['build_app'] else None
        overrides = capabilities / owner / 'overrides.json'
        evidence = []
        if overrides.is_file():
            text = json.loads(overrides.read_text())
            notes = text.get('notes', []) + text.get('resource_notes', [])
            evidence = [n[:160] for n in notes if f'{s["module"]}.py' in n or f'`{s["module"]}`' in n or s['symbol'] in n]
        s['overrides_mentions'] = evidence
        out.setdefault(owner, []).append(s)
    for v in out.values():
        v.sort(key=lambda s: s['line'])
    return dict(sorted(out.items()))


def check(generated, reviewed):
    problems = []
    for cap, entry in reviewed['capabilities'].items():
        candidates = {s['variable']: s for s in generated.get(cap, [])}
        listed = set()
        for kind in ('switchable', 'retained'):
            for e in entry.get(kind, []):
                c = candidates.get(e['variable'])
                listed.add(e['variable'])
                if c is None:
                    problems.append(f'{cap}: {kind} {e["variable"]} is not a main.py service of {cap}')
                    continue
                for k in ('module', 'symbol'):
                    if c[k] != e[k]:
                        problems.append(f'{cap}: {e["variable"]}.{k} is {c[k]!r} in main.py, {e[k]!r} in the table')
                if kind == 'switchable':
                    if c['build_app'] != e.get('build_app'):
                        problems.append(f'{cap}: {e["variable"]} is passed to build_app as {c["build_app"]!r}')
                    if c['unavailable'] is not None and c['unavailable'] != e.get('unavailable'):
                        problems.append(f'{cap}: {e["variable"]} unavailable message is {c["unavailable"]!r} in api.py')
                    if 'storage' in e and not c['data_dir']:
                        problems.append(f'{cap}: {e["variable"]} has a storage lease but main.py passes no data_dir')
        for var in candidates:
            if var not in listed:
                problems.append(f'{cap}: main.py service {var} ({candidates[var]["symbol"]}) is neither switchable nor retained')
    return problems


def main():
    p = argparse.ArgumentParser()
    p.add_argument('--controller-dir', type=Path, required=True)
    p.add_argument('--capability-map', type=Path, required=True)
    p.add_argument('--capabilities', type=Path, required=True)
    p.add_argument('--out', type=Path)
    p.add_argument('--check', type=Path)
    args = p.parse_args()
    generated = generate(args.controller_dir, args.capability_map, args.capabilities)
    if args.out:
        args.out.write_text(json.dumps({'$comment': 'Generated by gen_service_map.py; do not edit.',
                                        'capabilities': generated}, indent=2) + '\n')
    if args.check:
        problems = check(generated, json.loads(args.check.read_text()))
        for line in problems:
            print('MISMATCH', line)
        print('service map check:', 'FAIL' if problems else 'PASS')
        return 1 if problems else 0
    return 0


if __name__ == '__main__':
    sys.exit(main())
