// Workload runner for the unmodified upstream TypeScript implementation.
// Run with the supplied Bun binary.  The source module is imported directly
// from /tmp/opencode/claude-code-bench; no upstream file is modified.

import fs from 'node:fs'

const DEFAULT_TS =
  '/tmp/opencode/claude-code-bench/mods/diff/hooks/views/layout/truncate-start/truncate-start.ts'
const sourcePath = process.env.KERNEL_TRUNCATE_TS ?? DEFAULT_TS
const { truncateStart } = await import(sourcePath)
const jsc = require('bun:jsc')

const MAGIC = 'CBKLWL01'
const OUT_MAGIC = 'CBKLOUT1'

function loadWorkload(path: string) {
  const data = fs.readFileSync(path)
  if (data.length < 16 || data.subarray(0, 8).toString('latin1') !== MAGIC) {
    throw new Error('bad workload magic')
  }
  const repeat = data.readUInt32LE(8)
  const count = data.readUInt32LE(12)
  const texts: string[] = new Array(count)
  const cells = new Uint32Array(count)
  let at = 16
  for (let i = 0; i < count; i++) {
    if (at + 8 > data.length) throw new Error('truncated case header')
    cells[i] = data.readUInt32LE(at)
    const len = data.readUInt32LE(at + 4)
    at += 8
    if (at + len > data.length) throw new Error('truncated case body')
    texts[i] = data.toString('utf8', at, at + len)
    at += len
  }
  if (at !== data.length) throw new Error('trailing bytes in workload')
  return { repeat, count, texts, cells }
}

const mode = Bun.argv[2]
const workloadPath = Bun.argv[3]
const workload = loadWorkload(workloadPath)
const { repeat, count, texts, cells } = workload
const ops = count * repeat

function dump(outPath: string) {
  const chunks: Buffer[] = []
  for (let i = 0; i < count; i++) {
    const result = truncateStart(texts[i], cells[i])
    const bytes = Buffer.from(result, 'utf8')
    const head = Buffer.allocUnsafe(4)
    head.writeUInt32LE(bytes.length, 0)
    chunks.push(head, bytes)
  }
  const header = Buffer.alloc(12)
  header.write(OUT_MAGIC, 0, 'latin1')
  header.writeUInt32LE(count, 8)
  fs.writeFileSync(outPath, Buffer.concat([header, ...chunks]))
}

function runPass() {
  let borrowed = 0
  let owned = 0
  let charUnits = 0
  let sink = 0
  const start = performance.now()
  for (let r = 0; r < repeat; r++) {
    for (let i = 0; i < count; i++) {
      const text = texts[i]!
      const result = truncateStart(text, cells[i]!)
      if (result === text) borrowed++
      else owned++
      charUnits += result.length
      sink = (sink + result.charCodeAt(result.length - 1)) | 0
    }
  }
  const ns = (performance.now() - start) * 1e6
  return { ns, borrowed, owned, charUnits, sink }
}

function bench(passes: number) {
  // Let JSC compile the imported module before timing.
  let warmSink = 0
  for (let i = 0, n = Math.min(20000, ops); n > 0; i = (i + 1) % count, n--) {
    warmSink += truncateStart(texts[i]!, cells[i]!).length
  }
  const passNs: number[] = []
  let last = { borrowed: 0, owned: 0, charUnits: 0, sink: 0 }
  for (let p = 0; p < passes; p++) {
    const result = runPass()
    passNs.push(result.ns)
    last = result
  }
  jsc.gcAndSweep()
  const before = jsc.heapStats()
  const allocPass = runPass()
  const after = jsc.heapStats()
  const report = {
    implementation: 'bun-original-ts',
    source: sourcePath,
    ops,
    cases: count,
    repeat,
    passes,
    pass_ns: passNs,
    alloc_scope:
      'single full pass after warmup; bun:jsc heapStats mimalloc counters and JSC heap size',
    malloc_count: after.mimalloc.malloc_count - before.mimalloc.malloc_count,
    malloc_requested_bytes:
      after.mimalloc.malloc_requested - before.mimalloc.malloc_requested,
    jsc_heap_growth_bytes: after.heapSize - before.heapSize,
    jsc_heap_capacity_growth_bytes: after.heapCapacity - before.heapCapacity,
    object_count_growth: after.objectCount - before.objectCount,
    borrowed: allocPass.borrowed,
    owned: allocPass.owned,
    char_units: allocPass.charUnits,
    sink: allocPass.sink,
    warmup_chars: warmSink,
    timing_sink: last.sink,
  }
  console.log(JSON.stringify(report))
}

if (mode === 'dump') {
  dump(Bun.argv[4])
} else if (mode === 'bench') {
  const passes = Number(Bun.argv[4] ?? 5)
  bench(passes)
} else {
  console.error('usage: bun bench.ts dump <workload> <out> | bench <workload> [passes]')
  process.exit(2)
}
