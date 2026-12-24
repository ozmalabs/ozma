// Differential parity check for owned JS, native N-API string/buffer/shared
// APIs, and the unmodified upstream implementation (esbuild bundle).

import fs from 'node:fs'
import crypto from 'node:crypto'
import { performance } from 'node:perf_hooks'
import { createRequire } from 'node:module'
import { parseWorkload, decodeTexts, makeOutputHeader, outputCapacity } from './workload.mjs'
import * as ownedModule from './truncate.mjs'

function parseArgs(argv) {
  const options = { bundle: '', addon: '', vectors: '', out: '', workloads: [] }
  for (let at = 0; at < argv.length; at++) {
    if (argv[at] === '--bundle') options.bundle = argv[++at]
    else if (argv[at] === '--addon') options.addon = argv[++at]
    else if (argv[at] === '--vectors') options.vectors = argv[++at]
    else if (argv[at] === '--out') options.out = argv[++at]
    else if (argv[at] === '--workload') {
      const entry = argv[++at]
      const split = entry.indexOf('=')
      if (split < 1) throw new Error(`bad workload argument ${entry}`)
      options.workloads.push([entry.slice(0, split), entry.slice(split + 1)])
    } else throw new Error(`unknown argument ${argv[at]}`)
  }
  if (!options.bundle || !options.addon || !options.vectors || !options.out) {
    throw new Error('usage: parity.mjs --bundle B --addon A --vectors V --out O [--workload name=path]')
  }
  return options
}

function runtimeInfo() {
  if (typeof Bun !== 'undefined') return { runtime: 'bun', version: Bun.version }
  return { runtime: 'node', version: process.versions.node }
}

function hasUnpairedSurrogate(text) {
  for (let index = 0; index < text.length; index++) {
    const unit = text.charCodeAt(index)
    if (unit >= 0xd800 && unit <= 0xdbff) {
      const next = index + 1 < text.length ? text.charCodeAt(index + 1) : 0
      if (next < 0xdc00 || next > 0xdfff) return true
      index++
    } else if (unit >= 0xdc00 && unit <= 0xdfff) {
      return true
    }
  }
  return false
}

function encodeDump(outputs) {
  const header = makeOutputHeader(outputs.length)
  const hash = crypto.createHash('sha256')
  hash.update(header)
  const lengthBytes = Buffer.allocUnsafe(4)
  let outputBytes = 0
  for (const bytes of outputs) {
    lengthBytes.writeUInt32LE(bytes.length, 0)
    hash.update(lengthBytes)
    hash.update(bytes)
    outputBytes += bytes.length
  }
  return { digest: hash.digest('hex'), output_bytes: outputBytes }
}

function decodeSharedOutput(addon, workload, capacity) {
  const { data, count, cells, offsets, lengths } = workload
  const output = Buffer.alloc(capacity)
  const outOffsets = new Uint32Array(count)
  const outLengths = new Int32Array(count)
  const total = addon.truncateShared(
    data, offsets, cells, output, outOffsets, outLengths, lengths,
  )
  if (total < 0) throw new Error(`truncateShared failed with ${total}`)
  const outputs = new Array(count)
  let borrowed = 0
  let owned = 0
  for (let index = 0; index < count; index++) {
    const length = outLengths[index]
    const start = outOffsets[index]
    if (length >= 0) {
      outputs[index] = output.subarray(start, start + length)
      owned++
    } else if (length === -1) {
      throw new Error(`invalid shared result at ${index}`)
    } else {
      outputs[index] = data.subarray(start, start - length - 2)
      borrowed++
    }
  }
  return { outputs, borrowed, owned, total }
}

const options = parseArgs(process.argv.slice(2))
const require = createRequire(import.meta.url)
const upstream = await import(options.bundle)
const truncateStart = upstream.truncateStart ?? upstream.default?.truncateStart
if (typeof truncateStart !== 'function') throw new Error('bundle has no truncateStart export')
let addon = null
let addonError = null
try {
  addon = require(options.addon)
  if (!addon || typeof addon.truncate !== 'function' ||
      typeof addon.truncateBorrowed !== 'function' ||
      typeof addon.truncateShared !== 'function') {
    throw new Error('addon is missing required exports')
  }
} catch (error) {
  addon = null
  addonError = String(error && error.message ? error.message : error)
}

const vectors = JSON.parse(fs.readFileSync(options.vectors, 'utf8'))
const mismatches = []
function record(kind, detail) {
  if (mismatches.length < 20) mismatches.push({ kind, ...detail })
}

const counts = {
  normal: 0,
  special: 0,
  owned_matches: 0,
  native_string_matches: 0,
  native_borrowed_matches: 0,
  native_borrowed_cases: 0,
  native_borrowed_borrowed_cases: 0,
  native_borrowed_owned_cases: 0,
  surrogate_owned_matches: 0,
  surrogate_native_rejected: 0,
  surrogate_cases: 0,
  invalid_cells_owned_matches: 0,
  invalid_cells_native_rejected: 0,
  invalid_cells_native_cases: 0,
  invalid_utf8_rejected: null,
  short_output_rejected: null,
}

const sharedInputs = []

for (const item of vectors.normal) {
  counts.normal++
  const text = item.text
  const cells = item.cells
  const expected = truncateStart(text, cells)
  const actual = ownedModule.truncateStart(text, cells)
  if (Object.is(actual, expected) || actual === expected) counts.owned_matches++
  else record('owned-normal', { text, cells, expected, actual })

  const validScalar = !hasUnpairedSurrogate(text)
  const cellsSupported = Number.isInteger(cells) && cells >= 0 && cells <= 0xffffffff
  if (!validScalar) {
    counts.surrogate_cases++
    if (actual === expected) counts.surrogate_owned_matches++
    if (addon) {
      let rejected = false
      try {
        addon.truncate(text, cells)
      } catch {
        rejected = true
      }
      if (rejected) counts.surrogate_native_rejected++
      else record('native-surrogate-not-rejected', { text, cells })
    }
    continue
  }
  if (!cellsSupported) continue
  const expectedBytes = Buffer.from(expected, 'utf8')
  if (addon) {
    const nativeString = addon.truncate(text, cells)
    if (nativeString === expected) counts.native_string_matches++
    else record('native-string', { text, cells, expected, actual: nativeString })

    const input = Buffer.from(text, 'utf8')
    const output = Buffer.alloc(Math.max(3, input.length + 3))
    const code = addon.truncateBorrowed(input, cells, output)
    counts.native_borrowed_cases++
    let bytes
    if (code >= 0) {
      bytes = output.subarray(0, code)
      counts.native_borrowed_owned_cases++
    } else if (code <= -2) {
      bytes = input.subarray(0, -code - 2)
      counts.native_borrowed_borrowed_cases++
    } else {
      bytes = null
    }
    if (bytes !== null && Buffer.compare(bytes, expectedBytes) === 0) {
      counts.native_borrowed_matches++
    } else {
      record('native-borrowed', { text, cells, code, expected: expectedBytes.toString('utf8'), actual: bytes?.toString('utf8') ?? null })
    }
    sharedInputs.push({ text, cells, expectedBytes, input, code })
  }
}

for (const item of vectors.special) {
  counts.special++
  const text = item.text
  const cells = item.cells === 'NaN' ? NaN
    : item.cells === 'Infinity' ? Infinity
      : item.cells === '-Infinity' ? -Infinity
        : Number(item.cells)
  const expected = truncateStart(text, cells)
  const actual = ownedModule.truncateStart(text, cells)
  if (actual === expected) counts.invalid_cells_owned_matches++
  else record('owned-special', { text, cells: String(item.cells), expected, actual })
  if (!addon) continue
  const validScalar = !hasUnpairedSurrogate(text)
  if (!validScalar) continue
  counts.invalid_cells_native_cases++
  let stringRejected = false
  try {
    addon.truncate(text, cells)
  } catch {
    stringRejected = true
  }
  const input = Buffer.from(text, 'utf8')
  const output = Buffer.alloc(Math.max(3, input.length + 3))
  let borrowedRejected = false
  try {
    addon.truncateBorrowed(input, cells, output)
  } catch {
    borrowedRejected = true
  }
  if (stringRejected && borrowedRejected) counts.invalid_cells_native_rejected++
  else record('native-special-not-rejected', { text, cells: String(item.cells), stringRejected, borrowedRejected })
}

const workloadDigests = {}
if (addon) {
  for (const [name, path] of options.workloads) {
    const raw = fs.readFileSync(path)
    const workload = parseWorkload(raw)
    const texts = decodeTexts(workload)
    const upstreamOutputs = []
    const ownedOutputs = []
    const nativeStringOutputs = []
    for (let index = 0; index < workload.count; index++) {
      const expected = truncateStart(texts[index], workload.cells[index])
      const ownedResult = ownedModule.truncateStart(texts[index], workload.cells[index])
      if (ownedResult !== expected) record('workload-owned', { name, index })
      const nativeResult = addon.truncate(texts[index], workload.cells[index])
      if (nativeResult !== expected) record('workload-native-string', { name, index })
      upstreamOutputs.push(Buffer.from(expected, 'utf8'))
      ownedOutputs.push(Buffer.from(ownedResult, 'utf8'))
      nativeStringOutputs.push(Buffer.from(nativeResult, 'utf8'))
    }
    const shared = decodeSharedOutput(addon, workload, outputCapacity(workload))
    const expectedShared = aroundCompare(shared.outputs, upstreamOutputs, name)
    const upstreamDigest = encodeDump(upstreamOutputs)
    const ownedDigest = encodeDump(ownedOutputs)
    const nativeDigest = encodeDump(nativeStringOutputs)
    const sharedDigest = encodeDump(shared.outputs)
    workloadDigests[name] = {
      count: workload.count,
      upstream: upstreamDigest.digest,
      owned: ownedDigest.digest,
      native_string: nativeDigest.digest,
      native_shared: sharedDigest.digest,
      native_shared_borrowed_cases: shared.borrowed,
      native_shared_owned_cases: shared.owned,
      output_bytes: upstreamDigest.output_bytes,
      shared_matches: expectedShared,
    }
  }

  // Shared batch over all normal vectors with valid scalar text and supported
  // cells. This checks a single batch call, not only per-case calls.
  const valid = sharedInputs
  const offsets = new Uint32Array(valid.length)
  const lengths = new Uint32Array(valid.length)
  const cellsArray = new Uint32Array(valid.length)
  let totalInput = 0
  for (let index = 0; index < valid.length; index++) {
    offsets[index] = totalInput
    lengths[index] = valid[index].input.length
    cellsArray[index] = valid[index].cells
    totalInput += valid[index].input.length
  }
  const data = Buffer.allocUnsafe(totalInput)
  const outOffsets = new Uint32Array(valid.length)
  const outLengths = new Int32Array(valid.length)
  let capacity = 0
  for (let index = 0; index < valid.length; index++) {
    const copyAt = offsets[index]
    valid[index].input.copy(data, copyAt)
    capacity += Math.max(valid[index].input.length, 3)
  }
  const output = Buffer.alloc(capacity)
  const begin = performance.now()
  const total = addon.truncateShared(
    data, offsets, cellsArray, output, outOffsets, outLengths, lengths,
  )
  const sharedElapsedMs = Number((performance.now() - begin).toFixed(6))
  if (total < 0) {
    record('native-shared-batch-call', { total })
  } else {
    let matches = 0
    for (let index = 0; index < valid.length; index++) {
      const length = outLengths[index]
      const start = outOffsets[index]
      const bytes = length >= 0
        ? output.subarray(start, start + length)
        : data.subarray(start, start - length - 2)
      if (Buffer.compare(bytes, valid[index].expectedBytes) === 0) matches++
      else if (mismatches.length < 20) record('native-shared-batch-item', { index, length })
    }
    counts.native_shared_matches = matches
    counts.native_shared_cases = valid.length
  }

  // Failure-domain checks: invalid UTF-8, insufficient output capacity, and
  // invalid typed-buffer types.
  const invalid = Buffer.from([0xff, 0xfe, 0x80])
  const out = Buffer.alloc(32)
  counts.invalid_utf8_rejected = addon.truncateBorrowed(invalid, 1, out) === -1
  const tiny = Buffer.from('very/long/leading/dirs/file.ts', 'utf8')
  const smallOut = Buffer.alloc(2)
  counts.short_output_rejected = addon.truncateBorrowed(tiny, 12, smallOut) === -1
  const sharedInvalid = addon.truncateShared(
    invalid, new Uint32Array([0]), new Uint32Array([1]), out,
    new Uint32Array(1), new Int32Array(1), new Uint32Array([invalid.length]),
  )
  counts.invalid_utf8_shared_rejected = sharedInvalid === -1
  counts.shared_batch_elapsed_ms = sharedElapsedMs
}

const report = {
  type: 'parity',
  ...runtimeInfo(),
  bundle: options.bundle,
  addon_path: options.addon,
  addon_supported: addon !== null,
  addon_error: addonError,
  counts,
  mismatches,
  parity_ok: mismatches.length === 0 &&
    counts.owned_matches === counts.normal &&
    (addon === null || (
      counts.native_string_matches === sharedInputs.length &&
      counts.native_borrowed_matches === sharedInputs.length &&
      counts.native_shared_matches === sharedInputs.length &&
      counts.invalid_utf8_rejected === true &&
      counts.invalid_utf8_shared_rejected === true &&
      counts.short_output_rejected === true &&
      counts.invalid_cells_native_rejected === counts.invalid_cells_native_cases &&
      counts.surrogate_native_rejected === counts.surrogate_cases
    )),
  workload_digests: workloadDigests,
}
fs.writeFileSync(options.out, `${JSON.stringify(report, null, 2)}\n`)
process.stdout.write(`${JSON.stringify({ type: 'parity-summary', runtime: report.runtime, addon_supported: report.addon_supported, parity_ok: report.parity_ok, mismatches: mismatches.length })}\n`)
if (!report.parity_ok) process.exit(1)

function aroundCompare(sharedOutputs, upstreamOutputs, name) {
  if (sharedOutputs.length !== upstreamOutputs.length) {
    record('workload-shared-length', { name })
    return false
  }
  for (let index = 0; index < sharedOutputs.length; index++) {
    if (Buffer.compare(sharedOutputs[index], upstreamOutputs[index]) !== 0) {
      record('workload-shared', { name, index })
      return false
    }
  }
  return true
}
