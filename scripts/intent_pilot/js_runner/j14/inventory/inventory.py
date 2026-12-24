"""Read-only Ozagia syntax inventory. Only numeric spans cross with source in memory."""

import argparse
import hashlib
import json
import subprocess
import tempfile
from importlib.metadata import version
from pathlib import Path

from ozagia.index.js_bindings import parse

HERE = Path(__file__).resolve().parent
PACKAGE = Path('/tmp/opencode/ozma-js-newer/node_modules/@github/copilot')
PINS = {
    'npm-loader.js': '75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b',
    'index.js': 'b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d',
    'app.js': '4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03',
}
FUNCTIONS = {'function_declaration', 'function_expression', 'arrow_function',
             'method_definition', 'generator_function', 'generator_function_declaration'}
LOOPS = {'for_statement', 'for_in_statement', 'while_statement', 'do_statement'}


def scan(binary, data):
    root = parse(data, 'source.js').root_node
    events = bytearray()

    def emit(kind, start, end):
        events.extend(f'{kind} {start} {end}\n'.encode())

    cursor = root.walk()
    visited = 0
    while True:
        node = cursor.node
        visited += 1
        kind = node.type
        if node.is_error:
            emit('error', node.start_byte, node.end_byte)
        if node.is_missing:
            emit('missing', node.start_byte, node.end_byte)
        if kind in FUNCTIONS:
            emit('fn', node.start_byte, node.end_byte)
        elif kind in LOOPS:
            emit('loop', node.start_byte, node.end_byte)
        elif kind == 'return_statement':
            emit('return', node.start_byte, node.end_byte)
        elif kind in ('string_fragment', 'escape_sequence'):
            # Combine adjacent fragments and escapes at the first node of
            # each run, preserving preorder even across nested substitutions.
            parent = node.parent
            prev = node.prev_named_sibling
            if (parent.type in ('string', 'template_string') and not parent.has_error
                    and (prev is None or prev.type == 'template_substitution')):
                last = node
                while (following := last.next_named_sibling) is not None:
                    if following.type == 'template_substitution':
                        break
                    last = following
                emit('literal', node.start_byte, last.end_byte)
        if cursor.goto_first_child():
            continue
        while not cursor.goto_next_sibling():
            if not cursor.goto_parent():
                if visited != root.descendant_count:
                    raise ValueError('incomplete tree walk')
                result = subprocess.run([binary], check=True, stdout=subprocess.PIPE,
                                        input=f'{len(data)}\n'.encode() + data + events)
                return dict(json.loads(result.stdout), bytes=len(data), nodes=visited,
                            root_span=[root.start_byte, root.end_byte], has_error=root.has_error,
                            sha256=hashlib.sha256(data).hexdigest())


def fixtures(binary):
    js = (HERE / 'reply.js').read_text()

    def check(source, candidates, exact=0):
        row = scan(binary, source.encode())
        if (row['loop_return_candidates'], row['reference_matches']) != (candidates, exact):
            raise AssertionError(row)
        return row

    positive = check(js, 1, 1)
    assert positive['parts'] == [1] * 6 and not positive['has_error']
    check(js.replace('synthetic_reply', 'renamed'), 1)
    check(js.replace('13', '14'), 1)  # broad screen cannot certify arithmetic
    check(js.replace('ENDREPLY', 'CTXMARK_'), 0)
    check(js.replace('};\\n', '};'), 0)
    check(js.replace('```ts\\n', '```ts\\r\\n'), 0)
    check(js.replace('sample', 'example'), 0)
    check(js.replace('return result', '} function other(){return result'), 0)
    check(js.replace('result +=', 'const nested = () =>'), 0)
    comment = check('/* CTXMARK_ ' + js + ' */', 0)
    assert comment['raw'][:2] == [1, 1] and not any(comment['literal'])
    broken = check('function x( {', 0)
    assert broken['has_error'] and broken['errors'] + broken['missing'] > 0


def inventory(binary, package):
    meta = json.loads((package / 'package.json').read_bytes())
    if (meta['name'], meta['version']) != ('@github/copilot', '1.0.63'):
        raise ValueError('unexpected package')
    files = {}
    for name, pin in PINS.items():
        data = (package / name).read_bytes()
        if hashlib.sha256(data).hexdigest() != pin:
            raise ValueError(f'pin mismatch: {name}')
        files[name] = scan(binary, data)
    return dict(package=meta['name'], version=meta['version'], files=files,
                parser={p: version(p) for p in ('tree-sitter', 'tree-sitter-typescript')},
                placement_enabled=False)


if __name__ == '__main__':
    cli = argparse.ArgumentParser()
    cli.add_argument('--package', type=Path, default=PACKAGE)
    mode = cli.add_mutually_exclusive_group()
    mode.add_argument('--fixtures-only', action='store_true')
    mode.add_argument('--check', action='store_true')
    args = cli.parse_args()
    with tempfile.TemporaryDirectory(dir=HERE) as tmp:
        binary = Path(tmp) / 'scan'
        subprocess.run(['rustc', '--edition=2021', '-O', HERE / 'scan.rs', '-o', binary], check=True)
        fixtures(binary)
        if not args.fixtures_only:
            report = inventory(binary, args.package)
            if args.check:
                if report != json.loads((HERE / 'report.json').read_text()):
                    raise SystemExit('inventory differs from archived evidence')
            else:
                print(json.dumps(report, indent=2, sort_keys=True))
