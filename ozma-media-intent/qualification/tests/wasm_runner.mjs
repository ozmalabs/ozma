// Execute the real wasm32 qualification module in Node.
// Usage: node tests/wasm_runner.mjs <module.wasm> <adapter-trace.json>
import fs from 'node:fs'
import process from 'node:process'

const [, , wasmPath, adapterPath] = process.argv
if (!wasmPath || !adapterPath) {
  console.error('usage: wasm_runner.mjs <module.wasm> <adapter-trace.json>')
  process.exit(2)
}

const bytes = fs.readFileSync(wasmPath)
const module = new WebAssembly.Module(bytes)
const imports = WebAssembly.Module.imports(module)
if (imports.length !== 0) {
  console.error(`unexpected wasm imports: ${JSON.stringify(imports)}`)
  process.exit(1)
}
const instance = new WebAssembly.Instance(module, {})
const exports = instance.exports
const required = [
  'memory',
  'qual_input_reserve',
  'qual_set_input',
  'qual_run_owner',
  'qual_run_owner_authoritative',
  'qual_run_adapter',
  'qual_result_ptr',
]
for (const name of required) {
  if (!(name in exports)) {
    console.error(`missing wasm export ${name}`)
    process.exit(1)
  }
}
for (const name of required.filter((name) => name !== 'memory')) {
  if (typeof exports[name] !== 'function') {
    console.error(`wasm export ${name} is not callable`)
    process.exit(1)
  }
}

const encoder = new TextEncoder()
const decoder = new TextDecoder('utf-8', { fatal: true })

function readResult(length) {
  const resultPtr = exports.qual_result_ptr() >>> 0
  const resultBytes = new Uint8Array(exports.memory.buffer, resultPtr, length)
  const text = decoder.decode(resultBytes.slice())
  const parsed = JSON.parse(text)
  return { parsed, length, text }
}

function run(entry, inputText) {
  const input = encoder.encode(inputText)
  const ptr = exports.qual_input_reserve(input.length) >>> 0
  if (!ptr && input.length > 0) throw new Error('qual_input_reserve returned null')
  new Uint8Array(exports.memory.buffer, ptr, input.length).set(input)
  const accepted = exports.qual_set_input(ptr, input.length) >>> 0
  if (input.length > 0 && accepted !== input.length) {
    throw new Error(`qual_set_input accepted ${accepted} of ${input.length} bytes`)
  }
  const length = exports[entry]() >>> 0
  return readResult(length)
}

function runEmbedded(entry) {
  const length = exports[entry]() >>> 0
  return readResult(length)
}

function assertEnvelope(label, result, minimumCases) {
  if (!result.parsed.ok) {
    console.error(`${label} failed in wasm: ${JSON.stringify(result.parsed.errors, null, 2)}`)
    process.exit(1)
  }
  if (typeof result.parsed.cases !== 'number' || result.parsed.cases < minimumCases) {
    console.error(`${label} reported unexpected case count ${result.parsed.cases}`)
    process.exit(1)
  }
  if (result.parsed.sdk_commit !== 'ac4f7cd7e59e2b2618de3bbd8f42f87f1bab5144') {
    console.error(`${label} reported unexpected SDK commit ${result.parsed.sdk_commit}`)
    process.exit(1)
  }
  if (result.parsed.sdk_blob !== '72226f07e7bf1b7bdb32393dd481de8127b452bc') {
    console.error(`${label} reported unexpected SDK blob ${result.parsed.sdk_blob}`)
    process.exit(1)
  }
  if (result.parsed.sdk_sha256 !== '93009c1484eaaac9c541c220691d8c0738b0e4e9c193038c0e0c3acfc74f7b63') {
    console.error(`${label} reported unexpected SDK source digest ${result.parsed.sdk_sha256}`)
    process.exit(1)
  }
  if (result.parsed.vectors_sha256 !== '741fafa02588be6f79161df77ce0923e4d8ae8a27426756ba6db60fc1afe014a') {
    console.error(`${label} reported unexpected I5 vectors digest ${result.parsed.vectors_sha256}`)
    process.exit(1)
  }
  console.log(`${label}: ${result.parsed.cases} cases passed (${result.length} bytes JSON)`)
}

// The authoritative I5 corpus is embedded into the wasm from docs at build time.
const ownerCombined = runEmbedded('qual_run_owner_authoritative')
assertEnvelope('wasm owner trace', ownerCombined, 13)
if (ownerCombined.parsed.cases !== 13) {
  console.error(`expected 13 I5 readiness cases, got ${ownerCombined.parsed.cases}`)
  process.exit(1)
}

// Supplying the same authoritative corpus explicitly yields identical JSON.
const authoritativePath = new URL('../../../docs/media-migration/i5-readiness-vectors.json', import.meta.url)
const ownerSupplied = run('qual_run_owner', fs.readFileSync(authoritativePath, 'utf8'))
assertEnvelope('wasm owner trace supplied', ownerSupplied, 13)
if (ownerSupplied.text !== ownerCombined.text) {
  console.error('embedded and supplied authoritative I5 corpus results differ')
  process.exit(1)
}

const adapterText = fs.readFileSync(adapterPath, 'utf8')
const adapterCombined = run('qual_run_adapter', adapterText)
assertEnvelope('wasm adapter trace', adapterCombined, 15)

const repeat = run('qual_run_adapter', adapterText)
if (!repeat.parsed.ok || repeat.parsed.cases !== adapterCombined.parsed.cases) {
  console.error('wasm adapter trace was not deterministic across runs')
  process.exit(1)
}

const bad = run('qual_run_owner', '{broken')
if (bad.parsed.ok || bad.parsed.cases !== 0 || !String(bad.parsed.errors[0]).includes('invalid JSON input')) {
  console.error(`wasm invalid-input result unexpected: ${bad.text}`)
  process.exit(1)
}
console.log('wasm invalid-input refusal: ok')
console.log(`wasm qualification: exports ${required.join(',')}; no imports`)
