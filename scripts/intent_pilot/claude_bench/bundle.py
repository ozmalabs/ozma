"""Build the pinned diff entry in a disposable tree. Keep hook registration local."""

import json
import subprocess
import tempfile
from pathlib import Path
from time import perf_counter

from run import digest

TARGET = 'mods/diff/hooks/register.ts'
WASM = 'mods/diff/hooks/width.wasm'
PIN = '88b27371c78583f1b0142634950245f0f254c57e48ed4b6cde90f3a1e5dc3b50'
TREE = 'eb4f836b632f0d2fa69ab1a76dea6b278bdc9aae'


def apply(root: Path, esbuild: Path):
    start = perf_counter()
    exe = esbuild.resolve()
    tree = subprocess.check_output(['git', 'rev-parse', 'HEAD:mods/diff/hooks'], cwd=root, text=True).strip()
    if tree != TREE or subprocess.check_output(['git', 'status', '--porcelain', '--', 'mods/diff/hooks'], cwd=root):
        raise ValueError('unexpected diff source')
    version = subprocess.check_output([exe, '--version'], text=True).strip()
    if version != '0.25.12':
        raise ValueError('unreviewed esbuild version')
    with tempfile.TemporaryDirectory() as tmp:
        output = Path(tmp) / 'entry.js'
        meta = Path(tmp) / 'meta.json'
        subprocess.run([exe, TARGET, '--bundle', '--format=esm', '--platform=neutral', '--external:claude-code',
                        '--log-level=error', f'--outfile={output}', f'--metafile={meta}'], cwd=root, check=True)
        graph = json.loads(meta.read_bytes())
        inputs = graph['inputs']
        if any(not k.startswith('mods/diff/hooks/') for k in inputs) or any(
                obj['imports'] or obj['exports'] != ['register'] for obj in graph['outputs'].values()):
            raise ValueError('unexpected closure')
        text = output.read_text()
    # The mod loader requires the declaration itself to be exported.
    trailer = 'export {\n  register\n};\n'
    declaration = 'function register(on) {'
    if not text.endswith(trailer) or text.count(declaration) != 1:
        raise ValueError('unknown entry shape')
    code = text.removesuffix(trailer).replace(declaration, 'export ' + declaration).encode()
    if digest(code) != PIN:
        raise ValueError('unreviewed bundle output')
    (root / TARGET).write_bytes(code)
    return {'build_ms': (perf_counter() - start) * 1000, 'inputs': len(inputs), 'bytes': len(code),
            'source_bytes': sum(v['bytes'] for v in inputs.values()), 'tree': tree, 'esbuild': version,
            'entry_sha256': digest(code)}


def wasm(root: Path):
    start = perf_counter()
    source = Path(__file__).with_name('width_wasm.rs')
    subprocess.run(['rustc', '--edition=2021', '--target', 'wasm32-unknown-unknown', '-C', 'opt-level=3',
                    '-C', 'link-arg=--max-memory=1179648', '-C', 'panic=abort', '--crate-type', 'cdylib',
                    source, '-o', root / WASM], check=True)
    path = root / TARGET
    if digest(path.read_bytes()) != PIN:
        raise ValueError('unknown bundle')
    text = path.read_text()
    for fn, mode in [('cellWidth', 0), ('chargedWidth', 1)]:
        head = f'function {fn}(text) {{'
        if text.count(head) != 1:
            raise ValueError(fn)
        text = text.replace(head, head + f'\n  if (dWidth && text.length <= 4096) return dWidth(text, {mode});')
    hook = 'on("session.start", async ($, e, next) => {'
    if text.count(hook) != 1:
        raise ValueError('unexpected registration')
    path.write_text('let dWidth;\n' + text.replace(hook, hook + '''
    const dModule = await $.wasm.compile("./width.wasm");
    const dInstance = await WebAssembly.instantiate(dModule, {});
    const dExports = dInstance.exports;
    const dInput = new Uint16Array(dExports.memory.buffer, dExports.offset(), 4096);
    dWidth = (s, mode) => {
      for (let i = 0; i < s.length; i++) dInput[i] = s.charCodeAt(i);
      return dExports.width(s.length, mode);
    };
'''))
    data = (root / WASM).read_bytes()
    return {'sha256': digest(data), 'bytes': len(data), 'build_ms': (perf_counter() - start) * 1000}
