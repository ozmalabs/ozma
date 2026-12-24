// Reference runner. Under Bun it can import the unmodified upstream TS module
// directly; under Node it imports the esbuild bundle of the same source.

import fs from 'node:fs'
import crypto from 'node:crypto'
import { performance } from 'node:perf_hooks'
import { parseWorkload, decodeTexts, makeOutputHeader, memorySnapshot } from './workload.mjs'

function parseArgs(argv) {
  const options = { source: '', workload: '', out: '' }
  for (let at = 0; at < argv.length; at++) {
    if (argv[at] === '--source') options.source = argv[++at]
    else if (argv[at] === '--workload') options.workload = argv[++at]
    else if (argv[at] === '--out') options.out = argv[++at]
    else throw new Error(`unknown argument ${argv[at]}`)
  }
  if (!options.source || !options.workload || !options.out) {
    throw new Error('usage: reference.mjs --source S --workload W --out O')
  }
  return options
}

function runtimeInfo() {
  if (typeof Bun !== 'undefined') return { runtime: 'bun', version: Bun.version }
  return { runtime: 'node', version: process.versions.node }
}

const options = parseArgs(process.argv.slice(2))
const importStart = performance.now()
const mod = await import(options.source)
const importMs = performance.now() - importStart
const truncateStart = mod.truncateStart ?? mod.default?.truncateStart
if (typeof truncateStart !== 'function') throw new Error('source has no truncateStart export')

const raw = fs.readFileSync(options.workload)
const workload = parseWorkload(raw)
const texts = decodeTexts(workload)
const { count, cells } = workload
const runStart = performance.now()
const results = new Array(count)
const header = makeOutputHeader(count)
const hash = crypto.createHash('sha256')
hash.update(header)
const lengthBytes = Buffer.allocUnsafe(4)
const chunks = [header]
let outputBytes = 0
let borrowed = 0
let owned = 0
for (let index = 0; index < count; index++) {
  const result = truncateStart(texts[index], cells[index])
  results[index] = result
  if (result === texts[index]) borrowed++
  else owned++
  const bytes = Buffer.from(result, 'utf8')
  lengthBytes.writeUInt32LE(bytes.length, 0)
  hash.update(lengthBytes)
  hash.update(bytes)
  chunks.push(Buffer.from(lengthBytes), bytes)
  outputBytes += bytes.length
}
const runMs = performance.now() - runStart
const digest = hash.digest('hex')
fs.writeFileSync(options.out, Buffer.concat(chunks))
process.stdout.write(`${JSON.stringify({
  type: 'reference',
  ...runtimeInfo(),
  source: options.source,
  workload: options.workload,
  count,
  output_bytes: outputBytes,
  borrowed,
  owned,
  digest,
  timing: {
    import_ms: Number(importMs.toFixed(6)),
    run_ms: Number(runMs.toFixed(6)),
  },
  memory: memorySnapshot(),
})}\n`)
