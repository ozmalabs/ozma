// Real WebAssembly execution of the shared playback-intent trace in Node.
// Usage: node tests/wasm_runner.mjs <ozma_media_intent.wasm> <trace.tsv>
import fs from 'node:fs'
import process from 'node:process'

const [, , wasmPath, tracePath] = process.argv
if (!wasmPath || !tracePath) {
  console.error('usage: node wasm_runner.mjs <module.wasm> <trace.tsv>')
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
for (const name of ['dispatch', 'state', 'reset', 'memory']) {
  if (!(name in exports)) {
    console.error(`missing wasm export ${name}`)
    process.exit(1)
  }
}
for (const name of ['dispatch', 'state', 'reset', 'admission_buffer', 'admit_playback_json']) {
  if (typeof exports[name] !== 'function') {
    console.error(`wasm export ${name} is not callable`)
    process.exit(1)
  }
}

function unsigned(value, lineNo) {
  if (value === '-') return '-'
  if (!/^\d+$/.test(value)) throw new Error(`line ${lineNo}: bad integer ${value}`)
  const parsed = Number(value)
  if (!Number.isSafeInteger(parsed)) throw new Error(`line ${lineNo}: integer overflow ${value}`)
  return parsed
}

function readState() {
  const value = exports.state()
  if (!Number.isInteger(value) || value < 0 || value > 5) {
    throw new Error(`unexpected state() return ${value}`)
  }
  return value
}

const lines = fs.readFileSync(tracePath, 'utf8').split(/\r?\n/)
let steps = 0
for (let index = 0; index < lines.length; index += 1) {
  const lineNo = index + 1
  const line = lines[index].trim()
  if (!line || line.startsWith('#')) continue
  const columns = line.split(/\s+/)
  if (columns.length !== 5) throw new Error(`line ${lineNo}: expected 5 columns`)
  const [action, generationText, sequenceText, expectedReturnText, expectedStateText] = columns
  const expectedState = unsigned(expectedStateText, lineNo)
  let actualReturn = '-'
  if (action === 'state') {
    if (expectedReturnText !== '-') throw new Error(`line ${lineNo}: state has no return`)
    actualReturn = '-'
  } else if (action === 'reset') {
    if (expectedReturnText !== '-') throw new Error(`line ${lineNo}: reset has no return`)
    exports.reset()
    actualReturn = '-'
  } else {
    const op = unsigned(action, lineNo)
    const generation = unsigned(generationText, lineNo)
    const sequence = unsigned(sequenceText, lineNo)
    actualReturn = exports.dispatch(op, generation, sequence)
  }
  const actualState = readState()
  const expectedReturn = unsigned(expectedReturnText, lineNo)
  if (actualReturn !== expectedReturn) {
    throw new Error(
      `line ${lineNo}: dispatch returned ${actualReturn}, expected ${expectedReturn}`,
    )
  }
  if (actualState !== expectedState) {
    throw new Error(`line ${lineNo}: state() returned ${actualState}, expected ${expectedState}`)
  }
  steps += 1
}

if (steps < 50) throw new Error(`trace unexpectedly short: ${steps}`)
console.log(`wasm trace: ${steps} steps passed (${wasmPath})`)

const admissionPtr = exports.admission_buffer() >>> 0
if (!admissionPtr) throw new Error('admission_buffer returned null')
if ((exports.admission_buffer() >>> 0) !== admissionPtr) {
  throw new Error('admission_buffer pointer is not stable')
}
if (admissionPtr + 4096 > exports.memory.buffer.byteLength) {
  throw new Error('admission_buffer does not expose 4096 bytes in linear memory')
}

const encoder = new TextEncoder()
function writeAdmissionBytes(bytes) {
  if (bytes.length > 4096) throw new Error('admission test payload too large')
  new Uint8Array(exports.memory.buffer, admissionPtr, bytes.length).set(bytes)
  return exports.admit_playback_json(bytes.length) >>> 0
}
function admitObject(value) {
  return writeAdmissionBytes(encoder.encode(JSON.stringify(value)))
}
function liveInput(overrides = {}) {
  return {
    owner_id: 'wasm-player-11',
    encoder_id: 'wasm-encoder-4',
    destination_id: 'wasm-output-hdmi',
    session_id: 'wasm-session-7b1e',
    generation: 2,
    sequence: 3,
    feedback: true,
    writer_count: 1,
    stop_reachable: true,
    status_available: true,
    operation: 'pause',
    state: 'playing',
    ...overrides,
  }
}

if (admitObject(liveInput()) !== 1) throw new Error('valid live playing pause refused in wasm')
if (admitObject(liveInput({ state: 'ready', operation: 'play', sequence: 0 })) !== 1) {
  throw new Error('valid initial ready play refused in wasm')
}
const refusalMutations = [
  { feedback: false },
  { writer_count: 0 },
  { writer_count: 2 },
  { stop_reachable: false },
  { status_available: false },
  { stop_reachable: true, status_available: false },
  { stop_reachable: false, status_available: true },
  { sequence: 0 },
  { generation: 0 },
  { owner_id: '' },
  { encoder_id: '   ' },
  { destination_id: 'bad\nidentity' },
  { session_id: '' },
  { state: 'ended' },
  { state: 'failed' },
  { state: 'unknown' },
  { operation: 'invalid' },
]
for (const mutation of refusalMutations) {
  const label = JSON.stringify(mutation)
  if (admitObject(liveInput(mutation)) !== 0) {
    throw new Error(`wasm live mutation was admitted: ${label}`)
  }
}
const missingStatus = liveInput()
delete missingStatus.status_available
if (admitObject(missingStatus) !== 0) {
  throw new Error('wasm input without status_available was admitted')
}
if (admitObject(liveInput({ state: 'paused', operation: 'seek', sequence: 0 })) !== 0) {
  throw new Error('paused sequence 0 was admitted in wasm')
}
if (admitObject(liveInput({ state: 'paused', operation: 'resume', sequence: 1 })) !== 1) {
  throw new Error('live paused resume with sequence 1 refused in wasm')
}
if (admitObject(liveInput({ state: 'playing', operation: 'stop', sequence: 5 })) !== 1) {
  throw new Error('live playing stop with sequence 5 refused in wasm')
}
if (writeAdmissionBytes(encoder.encode('{broken')) !== 0) {
  throw new Error('invalid JSON admitted in wasm')
}
if (writeAdmissionBytes(new Uint8Array(0)) !== 0) {
  throw new Error('empty input admitted in wasm')
}
if ((exports.admit_playback_json(4097) >>> 0) !== 0) {
  throw new Error('oversized input admitted in wasm')
}
// The exposed admission buffer is 4096 writable bytes.
new Uint8Array(exports.memory.buffer, admissionPtr, 4096).fill(0xa5)
if (new Uint8Array(exports.memory.buffer, admissionPtr, 4096)[4095] !== 0xa5) {
  throw new Error('admission buffer is not writable across 4096 bytes')
}
if ((exports.admit_playback_json(4096) >>> 0) !== 0) {
  throw new Error('garbage buffer admitted in wasm')
}
console.log('wasm admission: live mutations passed (4096-byte buffer)')
