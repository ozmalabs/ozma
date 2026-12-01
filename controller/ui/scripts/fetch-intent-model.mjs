import { createHash } from 'node:crypto'
import { mkdir, readFile, rm, writeFile } from 'node:fs/promises'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const output = join(root, 'public/models/intent/all-MiniLM-L6-v2')
const revision = 'cb3d680149bf9a3209564e1b27ab3bb355b65707'
const assets = [
  ['config.json', '7135149f7cffa1a573466c6e4d8423ed73b62fd2332c575bf738a0d033f70df7'],
  ['vocab.txt', '07eced375cec144d27c900241f3e339478dec958f92fddbc551f295c992038a3'],
  ['onnx/model_int8.onnx', 'afdb6f1a0e45b715d0bb9b11772f032c399babd23bfc31fed1c170afc848bdb1'],
]
const licenseUrl = 'https://raw.githubusercontent.com/UKPLab/sentence-transformers/v3.4.1/LICENSE'
const licenseHash = '624b030fd62b8b989dd502d5bb6322cbc0dbb524ab9c9708f32efe33d7275735'

async function fetchVerified(url, expectedHash) {
  const response = await fetch(url)
  if (!response.ok) throw new Error(`Download failed (${response.status}): ${url}`)
  const bytes = Buffer.from(await response.arrayBuffer())
  const actual = createHash('sha256').update(bytes).digest('hex')
  if (actual !== expectedHash) throw new Error(`SHA-256 mismatch for ${url}: ${actual}`)
  return bytes
}

for (const [path, hash] of assets) {
  const url = `https://huggingface.co/Xenova/all-MiniLM-L6-v2/resolve/${revision}/${path}`
  const bytes = await fetchVerified(url, hash)
  const destination = join(output, path)
  await mkdir(dirname(destination), { recursive: true })
  await writeFile(destination, bytes)
  console.log(`${path}: ${bytes.byteLength} bytes sha256=${hash}`)
}

const license = await fetchVerified(licenseUrl, licenseHash)
await writeFile(join(output, 'LICENSE'), license)
const ortDist = join(root, 'node_modules/onnxruntime-web/dist')
const runtimeDir = join(root, 'public/vendor/onnxruntime-web')
await rm(runtimeDir, { recursive: true, force: true })
await mkdir(runtimeDir, { recursive: true })
for (const filename of [
  'ort-wasm-simd-threaded.jsep.mjs',
  'ort-wasm-simd-threaded.jsep.wasm',
]) {
  const bytes = await readFile(join(ortDist, filename))
  await writeFile(join(runtimeDir, filename), bytes)
  console.log(`onnxruntime-web/${filename}: ${bytes.byteLength} bytes`)
}
await writeFile(join(output, 'PROVENANCE.md'), `# Local intent model provenance\n\n- Model: Xenova/all-MiniLM-L6-v2\n- Immutable revision: ${revision}\n- Source model: sentence-transformers/all-MiniLM-L6-v2\n- Model license: Apache-2.0; included as LICENSE (Sentence Transformers v3.4.1)\n- Runtime: onnxruntime-web 1.22.0, installed from the exact package version in package-lock.json.\n- Quantization: upstream ONNX int8 artifact; no local quantization/conversion.\n- Fetch/build: run \`npm ci\` then \`npm run fetch:intent-model\`; this script verifies SHA-256 before writing assets.\n- Inference is configured for local WASM only. Prompts are not sent to a service.\n\nThe model artifact is ${assets.find(([path]) => path.startsWith('onnx/'))[1] ? 'pinned and checksum-verified' : 'not pinned'}. Browser startup, latency, memory, and output-quality calibration have not been measured on target hardware.\n`)
