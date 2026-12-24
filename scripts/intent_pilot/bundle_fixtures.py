"""Deterministic builds of local fixture code only. No supplied script inputs."""

import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
LIST = 'message-list'
PAGER = 'pager'


def originals():
    return {name: (HERE / 'components' / (name + '.js')).read_bytes() for name in (LIST, PAGER)}


def variants(esbuild, rollup):
    esbuild = Path(esbuild).resolve()
    scripts = originals()
    rows, pager = scripts[LIST], scripts[PAGER]
    noise = '/* unrelated café */\nconst buildMarker = 42;\n'.encode()
    joined = noise + rows + b'\n' + pager
    altered = joined.replace(b'row.author;', b'row.text;')
    if altered == joined:
        raise ValueError('stale field mutation')

    def build(*options, source=joined):
        return subprocess.check_output([esbuild, '--bundle', '--format=iife', '--platform=browser',
                                        *options], input=source, timeout=15, cwd=HERE)

    def roll(*options):
        return subprocess.check_output([Path(rollup).resolve(), '--format', 'iife', '--silent', *options],
                                       input=joined, timeout=15, cwd=HERE)

    return {
        'joined': joined,
        'reordered': pager + b'\n' + noise + rows,
        'nested': b'(function(){\n' + joined + b'\n})();',
        'identifier_minified': build('--minify-identifiers', '--minify-whitespace'),
        'module_imports': build('--minify-identifiers', '--minify-whitespace',
                                source=b'import "./components/pager.js";\n'
                                       b'import "./components/message-list.js";\n'),
        'optimized': build('--minify'),
        'rollup': roll('--no-treeshake'),
        'tree_shaken': roll(),
        'changed_field': altered,
        'shadowed': b'(function(document){\n' + rows + b'\n})(window.document);\n' + pager,
        'shared_shadow': b'(function(window){\n' + joined + b'\n})(window);',
        'unrelated_scope': b'function unrelated(window, document) { return document; }\n' + joined,
        'shadow_after': (b'(function(){\n' + rows + b'\nvar Math = window.Math;\n})();\n' + pager),
        'duplicate': joined + b'\n' + rows,
        'overwrite': joined + b'\nwindow["OzmaMessageList"] = window.OzmaMessageList;\n',
    }
