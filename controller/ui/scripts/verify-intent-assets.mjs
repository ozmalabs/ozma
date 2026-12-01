import { createHash } from 'node:crypto'
import { access, readFile } from 'node:fs/promises'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const model = join(root, 'public/models/intent/all-MiniLM-L6-v2')
const runtime = join(root, 'public/vendor/onnxruntime-web')
const pinned = new Map([
  ['onnx/model_int8.onnx', 'afdb6f1a0e45b715d0bb9b11772f032c399babd23bfc31fed1c170afc848bdb1'],
  ['vocab.txt', '07eced375cec144d27c900241f3e339478dec958f92fddbc551f295c992038a3'],
  ['config.json', '7135149f7cffa1a573466c6e4d8423ed73b62fd2332c575bf738a0d033f70df7'],
])
const runtimeFiles = [
  'ort-wasm-simd-threaded.jsep.mjs',
  'ort-wasm-simd-threaded.jsep.wasm',
]

try {
  const packageJson = JSON.parse(await readFile(join(root, 'node_modules/onnxruntime-web/package.json'), 'utf8'))
  if (packageJson.version !== '1.22.0') throw new Error(`onnxruntime-web must be 1.22.0, found ${packageJson.version}`)
  for (const [path, expected] of pinned) {
    const bytes = await readFile(join(model, path))
    const actual = createHash('sha256').update(bytes).digest('hex')
    if (actual !== expected) throw new Error(`Wrong ${path}; run npm run fetch:intent-model`)
    console.log(`${path}: verified ${bytes.byteLength} bytes`)
  }
  for (const path of runtimeFiles) {
    await access(join(runtime, path))
    await access(join(root, 'node_modules/onnxruntime-web/dist', path))
  }
} catch (error) {
  console.error(`Local intent model assets are missing or invalid: ${error instanceof Error ? error.message : error}`)
  console.error('From controller/ui run: npm ci && npm run fetch:intent-model, then retry the release build.')
  process.exitCode = 1
}
