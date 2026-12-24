// Protocol worker for isolated fresh and persistent sessions.
// One JSON command per stdin line; one JSON reply per stdout line. All host
// state is session-scoped and reset explicitly; the ready frame is emitted
// only after the owned implementation and optional native addon are acquired.

import fs from 'node:fs'
import crypto from 'node:crypto'
import readline from 'node:readline'
import { performance } from 'node:perf_hooks'
import { createRequire } from 'node:module'
import {
  parseWorkload,
  decodeTexts,
  outputCapacity,
  makeOutputHeader,
  memorySnapshot,
  maxRssKiB,
} from './workload.mjs'

function parseArgs(argv) {
  const options = { impl: 'js', addon: '' }
  for (let at = 0; at < argv.length; at++) {
    if (argv[at] === '--impl') options.impl = argv[++at]
    else if (argv[at] === '--addon') options.addon = argv[++at]
    else throw new Error(`unknown argument ${argv[at]}`)
  }
  if (!['js', 'native-string', 'native-shared'].includes(options.impl)) {
    throw new Error(`unsupported impl ${options.impl}`)
  }
  return options
}

function runtimeInfo() {
  if (typeof Bun !== 'undefined') {
    return { runtime: 'bun', version: Bun.version }
  }
  return { runtime: 'node', version: process.versions.node }
}

function roundMs(value) {
  return Number(value.toFixed(6))
}

function msSince(start) {
  return roundMs(performance.now() - start)
}

async function main() {
  const bodyStart = performance.now()
  const options = parseArgs(process.argv.slice(2))
  const require = createRequire(import.meta.url)
  const ownedModule = await import('./truncate.mjs')
  const moduleMs = msSince(bodyStart)
  let addon = null
  let addonError = null
  let addonMs = 0
  if (options.impl !== 'js') {
    const addonStart = performance.now()
    try {
      addon = require(options.addon)
      if (!addon || typeof addon.truncateBorrowed !== 'function' ||
          typeof addon.truncateShared !== 'function') {
        throw new Error('addon is missing required exports')
      }
    } catch (error) {
      addonError = String(error && error.message ? error.message : error)
      addon = null
    }
    addonMs = msSince(addonStart)
  }

  const session = {
    calls: 0,
    sessions: 0,
    marker: null,
    scratch: new Uint8Array(64),
    nativeScratch: new Uint8Array(128),
    output: Buffer.alloc(0),
    outOffsets: new Uint32Array(0),
    outLengths: new Int32Array(0),
  }

  function nonzero(bytes) {
    for (let index = 0; index < bytes.length; index++) {
      if (bytes[index] !== 0) return true
    }
    return false
  }

  function debugState() {
    return {
      calls: session.calls,
      sessions: session.sessions,
      marker: session.marker,
      scratch_nonzero: nonzero(session.scratch),
      native_scratch_nonzero: nonzero(session.nativeScratch),
      held_output_nonzero: nonzero(session.output),
    }
  }

  function clearScratch() {
    session.calls = 0
    session.sessions = 0
    session.marker = null
    session.scratch.fill(0)
    session.nativeScratch.fill(0)
    session.output.fill(0)
    session.outOffsets.fill(0)
    session.outLengths.fill(0)
  }

  function ensureBuffers(capacity, count) {
    let grew = false
    if (session.output.length < capacity) {
      session.output = Buffer.alloc(capacity)
      grew = true
    }
    if (session.outOffsets.length < count) {
      session.outOffsets = new Uint32Array(count)
      session.outLengths = new Int32Array(count)
      grew = true
    }
    return grew
  }

  function runJsSession(workload, texts, repeat, useNativeString) {
    const { count, cells } = workload
    let sink = 0
    const runStart = performance.now()
    for (let pass = 0; pass < repeat; pass++) {
      for (let index = 0; index < count; index++) {
        const text = texts[index]
        const result = useNativeString
          ? addon.truncate(text, cells[index])
          : ownedModule.truncateStart(text, cells[index])
        sink = (sink + result.length + (result.length ? result.charCodeAt(result.length - 1) : 0)) | 0
      }
    }
    const runMs = msSince(runStart)
    const digestStart = performance.now()
    const header = makeOutputHeader(count)
    const hash = crypto.createHash('sha256')
    hash.update(header)
    const lengthBytes = Buffer.allocUnsafe(4)
    let outputBytes = 0
    let borrowed = 0
    let owned = 0
    for (let index = 0; index < count; index++) {
      const result = useNativeString
        ? addon.truncate(texts[index], cells[index])
        : ownedModule.truncateStart(texts[index], cells[index])
      if (!useNativeString) {
        if (result === texts[index]) borrowed++
        else owned++
      }
      const bytes = Buffer.from(result, 'utf8')
      lengthBytes.writeUInt32LE(bytes.length, 0)
      hash.update(lengthBytes)
      hash.update(bytes)
      outputBytes += bytes.length
    }
    const digestMs = msSince(digestStart)
    return {
      digest: hash.digest('hex'),
      run_ms: roundMs(runMs),
      digest_ms: roundMs(digestMs),
      borrowed: useNativeString ? null : borrowed,
      owned: useNativeString ? null : owned,
      output_bytes: outputBytes,
      sink,
    }
  }

  function runSharedSession(workload, repeat) {
    const { data, count, cells, offsets, lengths } = workload
    const capacity = outputCapacity(workload)
    const grew = ensureBuffers(capacity, count)
    const output = session.output
    const outOffsets = session.outOffsets
    const outLengths = session.outLengths
    const sizeBytes = data.length + cells.byteLength + offsets.byteLength +
      lengths.byteLength + output.length + outOffsets.byteLength + outLengths.byteLength
    let sink = 0
    const runStart = performance.now()
    for (let pass = 0; pass < repeat; pass++) {
      const total = addon.truncateShared(
        data, offsets, cells, output, outOffsets, outLengths, lengths,
      )
      if (total < 0) throw new Error(`truncateShared failed with ${total}`)
      sink = (sink + total) | 0
    }
    const runMs = msSince(runStart)
    const digestStart = performance.now()
    const total = addon.truncateShared(
      data, offsets, cells, output, outOffsets, outLengths, lengths,
    )
    if (total < 0) throw new Error(`truncateShared failed with ${total}`)
    const tailZero = !nonzero(output.subarray(total))
    const header = makeOutputHeader(count)
    const hash = crypto.createHash('sha256')
    hash.update(header)
    const lengthBytes = Buffer.allocUnsafe(4)
    let outputBytes = 0
    let borrowed = 0
    let owned = 0
    for (let index = 0; index < count; index++) {
      const length = outLengths[index]
      const start = outOffsets[index]
      let bytes
      if (length >= 0) {
        bytes = output.subarray(start, start + length)
        owned++
      } else if (length === -1) {
        throw new Error(`truncateShared invalid item ${index}`)
      } else {
        const borrowedLength = -length - 2
        if (borrowedLength !== lengths[index]) {
          throw new Error(`borrowed length mismatch at ${index}`)
        }
        bytes = data.subarray(start, start + borrowedLength)
        borrowed++
      }
      lengthBytes.writeUInt32LE(bytes.length, 0)
      hash.update(lengthBytes)
      hash.update(bytes)
      outputBytes += bytes.length
    }
    const digestMs = msSince(digestStart)
    return {
      digest: hash.digest('hex'),
      run_ms: roundMs(runMs),
      digest_ms: roundMs(digestMs),
      borrowed,
      owned,
      output_bytes: outputBytes,
      sink,
      tail_zero: tailZero,
      buffer_grew: grew,
      representation: {
        kind: 'shared-utf8-buffers',
        data_bytes: data.length,
        text_bytes: workload.textBytes,
        cells_bytes: cells.byteLength,
        offsets_bytes: offsets.byteLength,
        lengths_bytes: lengths.byteLength,
        output_bytes: output.length,
        out_offsets_bytes: outOffsets.byteLength,
        out_lengths_bytes: outLengths.byteLength,
        representation_bytes: sizeBytes,
        js_utf16_units_bytes: workload.utf16Units * 2,
      },
    }
  }

  async function handleCommand(command) {
    if (command.op === 'state') {
      return { type: 'state', state: debugState(), memory: memorySnapshot() }
    }
    if (command.op === 'reset') {
      const start = performance.now()
      clearScratch()
      return {
        type: 'reset',
        state: debugState(),
        reset_ms: msSince(start),
        memory: memorySnapshot(),
      }
    }
    if (command.op === 'mutate') {
      session.calls = 7
      session.sessions = 1
      session.marker = String(command.marker ?? 'sentinel')
      session.scratch.fill(0xa5)
      session.nativeScratch.fill(0x5a)
      if (session.output.length > 0) session.output.fill(0xcc)
      return { type: 'mutate', state: debugState() }
    }
    if (command.op === 'run') {
      const start = performance.now()
      const raw = fs.readFileSync(command.workload)
      const workload = parseWorkload(raw)
      const repeat = Number.isInteger(command.repeat) && command.repeat > 0
        ? command.repeat
        : workload.repeat
      let texts = null
      let representation = null
      const useNativeString = options.impl === 'native-string'
      if (options.impl === 'js' || useNativeString) {
        texts = decodeTexts(workload)
        representation = {
          kind: useNativeString ? 'js-strings-native-string-api' : 'js-strings',
          data_bytes: raw.length,
          text_bytes: workload.textBytes,
          js_utf16_units_bytes: workload.utf16Units * 2,
          representation_bytes_nominal: workload.utf16Units * 2,
        }
      }
      const loadMs = msSince(start)
      const result = useNativeString || options.impl === 'js'
        ? runJsSession(workload, texts, repeat, useNativeString)
        : runSharedSession(workload, repeat)
      const totalMs = msSince(start)
      const ops = workload.count * repeat
      session.calls += ops
      session.sessions += 1
      return {
        type: 'run',
        id: command.id ?? null,
        runtime: runtimeInfo(),
        impl: options.impl,
        digest: result.digest,
        timing: {
          load_ms: loadMs,
          run_ms: result.run_ms,
          digest_ms: result.digest_ms,
          total_ms: totalMs,
        },
        counts: {
          count: workload.count,
          repeat,
          ops,
          borrowed: result.borrowed ?? null,
          owned: result.owned ?? null,
          input_bytes: workload.textBytes,
          text_bytes: workload.textBytes,
          output_bytes: result.output_bytes,
          js_utf16_units_bytes: workload.utf16Units * 2,
        },
        representation: representation ?? result.representation ?? null,
        tail_zero: result.tail_zero ?? null,
        buffer_grew: result.buffer_grew ?? null,
        sink: result.sink,
        state: debugState(),
        memory: memorySnapshot(),
        max_rss_kib: maxRssKiB(),
      }
    }
    if (command.op === 'shutdown') {
      return { type: 'shutdown', state: debugState() }
    }
    return { type: 'error', error: `unknown op ${String(command.op)}` }
  }

  const info = runtimeInfo()
  const ready = {
    type: 'ready',
    runtime: info.runtime,
    runtime_version: info.version,
    impl: options.impl,
    addon_ok: options.impl === 'js' ? true : addon !== null,
    addon_error: addonError,
    acquire: {
      module_ms: moduleMs,
      addon_ms: addonMs,
      total_ms: msSince(bodyStart),
    },
    state: debugState(),
    memory: memorySnapshot(),
    max_rss_kib: maxRssKiB(),
  }
  process.stdout.write(`${JSON.stringify(ready)}\n`)

  const lines = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })
  for await (const line of lines) {
    if (!line.trim()) continue
    let command
    try {
      command = JSON.parse(line)
      const reply = await handleCommand(command)
      process.stdout.write(`${JSON.stringify(reply)}\n`)
      if (command.op === 'shutdown') break
    } catch (error) {
      const reply = {
        type: 'error',
        error: String(error && error.stack ? error.stack : error),
      }
      process.stdout.write(`${JSON.stringify(reply)}\n`)
    }
  }
}

main().catch((error) => {
  process.stderr.write(`${error && error.stack ? error.stack : error}\n`)
  process.exit(1)
})
