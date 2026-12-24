// In-process timing, acquisition, and representation comparison for owned JS
// and native Node-API string, borrowed typed-buffer, and shared-buffer APIs.

import fs from 'node:fs'
import { performance } from 'node:perf_hooks'
import { createRequire } from 'node:module'
import {
  parseWorkload,
  decodeTexts,
  outputCapacity,
  memorySnapshot,
} from './workload.mjs'
import * as owned from './truncate.mjs'

function parseArgs(argv) {
  const options = { workload: '', addon: '', passes: 5, repeat: 32, out: '' }
  for (let at = 0; at < argv.length; at++) {
    if (argv[at] === '--workload') options.workload = argv[++at]
    else if (argv[at] === '--addon') options.addon = argv[++at]
    else if (argv[at] === '--passes') options.passes = Number(argv[++at])
    else if (argv[at] === '--repeat') options.repeat = Number(argv[++at])
    else if (argv[at] === '--out') options.out = argv[++at]
    else throw new Error(`unknown argument ${argv[at]}`)
  }
  if (!options.workload || !options.addon || !options.out) {
    throw new Error('usage: microbench.mjs --workload W --addon A --out O')
  }
  return options
}

function runtimeInfo() {
  if (typeof Bun !== 'undefined') return { runtime: 'bun', version: Bun.version }
  return { runtime: 'node', version: process.versions.node }
}

function gc() {
  try {
    if (typeof Bun !== 'undefined') Bun.gc(true)
    else if (typeof global.gc === 'function') global.gc()
  } catch {
    // GC is advisory and may be unavailable.
  }
}

function median(values) {
  const sorted = [...values].sort((left, right) => left - right)
  const middle = Math.floor(sorted.length / 2)
  return sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2
}

function round(value, digits = 6) {
  return Number(value.toFixed(digits))
}

const options = parseArgs(process.argv.slice(2))
const info = runtimeInfo()
const require = createRequire(import.meta.url)

const raw = fs.readFileSync(options.workload)
const loadStart = performance.now()
const workload = parseWorkload(raw)
const texts = decodeTexts(workload)
const loadMs = performance.now() - loadStart
const { count, cells, offsets, lengths, data } = workload
const repeat = Math.max(1, options.repeat)
const passes = Math.max(1, options.passes)
const opsPerPass = count * repeat

const beforeAddon = memorySnapshot()
const addonStart = performance.now()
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
const addonMs = performance.now() - addonStart
const afterAddon = memorySnapshot()

gc()
const repBefore = memorySnapshot()
const capacity = outputCapacity(workload)
const outOffsets = new Uint32Array(count)
const outLengths = new Int32Array(count)
const output = Buffer.alloc(capacity)
const views = new Array(count)
const viewsStart = performance.now()
for (let index = 0; index < count; index++) {
  views[index] = data.subarray(offsets[index], offsets[index] + lengths[index])
}
const viewsMs = performance.now() - viewsStart
const encodeStart = performance.now()
const encoded = Buffer.allocUnsafe(workload.textBytes)
let encodeAt = 0
for (let index = 0; index < count; index++) {
  encodeAt += encoded.write(texts[index], encodeAt, 'utf8')
}
if (encodeAt !== workload.textBytes) throw new Error('UTF-8 encode size drift')
const encodeMs = performance.now() - encodeStart
const repAfter = memorySnapshot()
gc()
const repGcAfter = memorySnapshot()

const representation = {
  kind: 'shared-utf8-file-buffer',
  raw_data_bytes: data.length,
  text_bytes: workload.textBytes,
  cells_bytes: cells.byteLength,
  offsets_bytes: offsets.byteLength,
  lengths_bytes: lengths.byteLength,
  output_bytes: output.length,
  out_offsets_bytes: outOffsets.byteLength,
  out_lengths_bytes: outLengths.byteLength,
  views_count: views.length,
  representation_bytes: data.length + cells.byteLength + offsets.byteLength +
    lengths.byteLength + output.length + outOffsets.byteLength + outLengths.byteLength,
  js_utf16_units: workload.utf16Units,
  js_utf16_nominal_bytes: workload.utf16Units * 2,
  encoded_copy_bytes: encoded.length,
  build: {
    workload_parse_and_strings_ms: round(loadMs),
    views_ms: round(viewsMs),
    encode_from_strings_ms: round(encodeMs),
    addon_require_ms: round(addonMs),
  },
  memory: {
    before_representation: repBefore,
    after_representation: repAfter,
    after_gc: repGcAfter,
    before_addon: beforeAddon,
    after_addon: afterAddon,
  },
}

// Count output shape once using the shared native batch (or owned JS fallback).
let shape = null
if (addon) {
  const total = addon.truncateShared(
    data, offsets, cells, output, outOffsets, outLengths, lengths,
  )
  if (total < 0) throw new Error(`shared batch failed with ${total}`)
  let borrowed = 0
  let ownedCount = 0
  let ownedOutputBytes = 0
  let borrowedOutputBytes = 0
  let inputBytes = 0
  for (let index = 0; index < count; index++) {
    inputBytes += lengths[index]
    if (outLengths[index] >= 0) {
      ownedCount++
      ownedOutputBytes += outLengths[index]
    } else {
      borrowed++
      borrowedOutputBytes += -outLengths[index] - 2
    }
  }
  shape = {
    borrowed,
    owned: ownedCount,
    input_bytes: inputBytes,
    owned_output_bytes: ownedOutputBytes,
    borrowed_output_bytes: borrowedOutputBytes,
    output_bytes: ownedOutputBytes + borrowedOutputBytes,
  }
} else {
  let borrowed = 0
  let ownedCount = 0
  let ownedOutputBytes = 0
  let borrowedOutputBytes = 0
  let inputBytes = 0
  for (let index = 0; index < count; index++) {
    inputBytes += lengths[index]
    const result = owned.truncateStart(texts[index], cells[index])
    const bytes = Buffer.byteLength(result, 'utf8')
    if (result === texts[index]) {
      borrowed++
      borrowedOutputBytes += bytes
    } else {
      ownedCount++
      ownedOutputBytes += bytes
    }
  }
  shape = {
    borrowed,
    owned: ownedCount,
    input_bytes: inputBytes,
    owned_output_bytes: ownedOutputBytes,
    borrowed_output_bytes: borrowedOutputBytes,
    output_bytes: ownedOutputBytes + borrowedOutputBytes,
  }
}

const outputBuffer = Buffer.from(output.buffer, output.byteOffset, output.byteLength)

function timeArm(name, runPass) {
  const warmStart = performance.now()
  runPass()
  const warmupMs = performance.now() - warmStart
  const passNs = []
  let sink = 0
  for (let pass = 0; pass < passes; pass++) {
    const start = performance.now()
    sink = (sink + runPass()) | 0
    passNs.push(Math.round((performance.now() - start) * 1e6))
  }
  const med = median(passNs)
  return {
    name,
    ops_per_pass: opsPerPass,
    warmup_ms: round(warmupMs),
    pass_ns: passNs,
    median_ns: Math.round(med),
    ns_per_op: round(med / opsPerPass, 3),
    ops_per_second: Math.round(1e9 * opsPerPass / med),
    sink,
  }
}

const arms = []
arms.push(timeArm('js-owned', () => {
  let sink = 0
  for (let pass = 0; pass < repeat; pass++) {
    for (let index = 0; index < count; index++) {
      const result = owned.truncateStart(texts[index], cells[index])
      sink = (sink + result.length + (result.length ? result.charCodeAt(result.length - 1) : 0)) | 0
    }
  }
  return sink
}))

if (addon) {
  arms.push(timeArm('native-string', () => {
    let sink = 0
    for (let pass = 0; pass < repeat; pass++) {
      for (let index = 0; index < count; index++) {
        const result = addon.truncate(texts[index], cells[index])
        sink = (sink + result.length + (result.length ? result.charCodeAt(result.length - 1) : 0)) | 0
      }
    }
    return sink
  }))

  arms.push(timeArm('native-borrowed', () => {
    let sink = 0
    for (let pass = 0; pass < repeat; pass++) {
      for (let index = 0; index < count; index++) {
        const code = addon.truncateBorrowed(views[index], cells[index], output)
        sink = (sink + code) | 0
      }
    }
    return sink
  }))

  arms.push(timeArm('native-borrowed-decode', () => {
    let sink = 0
    for (let pass = 0; pass < repeat; pass++) {
      for (let index = 0; index < count; index++) {
        const code = addon.truncateBorrowed(views[index], cells[index], output)
        let result
        if (code >= 0) result = outputBuffer.toString('utf8', 0, code)
        else if (code <= -2) {
          result = data.toString('utf8', offsets[index], offsets[index] - code - 2)
        } else throw new Error(`borrowed call failed with ${code}`)
        sink = (sink + result.length + (result.length ? result.charCodeAt(result.length - 1) : 0)) | 0
      }
    }
    return sink
  }))

  arms.push(timeArm('native-shared-batch', () => {
    let sink = 0
    for (let pass = 0; pass < repeat; pass++) {
      const total = addon.truncateShared(
        data, offsets, cells, output, outOffsets, outLengths, lengths,
      )
      if (total < 0) throw new Error(`shared batch failed with ${total}`)
      sink = (sink + total) | 0
    }
    return sink
  }))
}

const copyModel = {
  input_bytes_single_pass: shape.input_bytes,
  output_bytes_single_pass: shape.output_bytes,
  borrowed_cases: shape.borrowed,
  owned_cases: shape.owned,
  js_owned: {
    input_bytes_copied_per_op: 0,
    output_bytes_allocated_per_op_nominal: shape.owned ? shape.owned_output_bytes / count : 0,
    note: 'fitting results return the original string identity; truncated results create one string',
  },
  native_string: {
    input_utf16_bytes_copied_per_op_nominal: count ? (workload.utf16Units * 2) / count : 0,
    result_bytes_per_op: shape.output_bytes / count,
    output_utf8_bytes_created_per_op_nominal: shape.output_bytes / count,
    note: 'N-API copies UTF-16 from JS and creates a new UTF-8 JS string on every result; identity is not preserved',
  },
  native_borrowed: {
    input_bytes_copied_per_op: 0,
    result_bytes_per_op: shape.output_bytes / count,
    output_bytes_written_per_op: shape.owned ? shape.owned_output_bytes / count : 0,
    note: 'input is borrowed in place; fitting results copy nothing and return a negative length; truncated results copy only into the shared output buffer',
  },
  native_shared_batch: {
    input_bytes_copied_per_op: 0,
    result_bytes_per_op: shape.output_bytes / count,
    output_bytes_written_per_op: shape.owned ? shape.owned_output_bytes / count : 0,
    note: 'same copy model as native-borrowed, plus one JS-to-native call per repeat over the shared buffers',
  },
  native_borrowed_decode: {
    input_bytes_copied_per_op: 0,
    result_bytes_per_op: shape.output_bytes / count,
    js_string_decoded_bytes_per_op_nominal: shape.output_bytes / count,
    note: 'no input encode per call; result bytes are decoded to a JS string every call',
  },
}

const report = {
  type: 'microbench',
  ...info,
  workload: options.workload,
  count,
  repeat,
  passes,
  ops_per_pass: opsPerPass,
  addon_supported: addon !== null,
  addon_error: addonError,
  representation,
  shape: shape,
  copy_model: copyModel,
  arms,
  memory_after: memorySnapshot(),
}
fs.writeFileSync(options.out, `${JSON.stringify(report, null, 2)}\n`)
process.stdout.write(`${JSON.stringify({
  type: 'microbench-summary',
  runtime: info.runtime,
  addon_supported: addon !== null,
  arms: arms.map((arm) => ({ name: arm.name, ns_per_op: arm.ns_per_op })),
})}\n`)
