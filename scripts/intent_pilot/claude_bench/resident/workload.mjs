// Shared workload framing for the held-out and saved differential fixtures.
// The binary layout matches the kernel experiment: magic, repeat, count, then
// per case (cells u32, byte length u32, UTF-8 bytes).

export const WL_MAGIC = 'CBKLWL01'
export const OUT_MAGIC = 'CBKLOUT1'

export function parseWorkload(raw) {
  if (!Buffer.isBuffer(raw) && !(raw instanceof Uint8Array)) {
    throw new Error('workload must be bytes')
  }
  const data = Buffer.isBuffer(raw) ? raw : Buffer.from(raw.buffer, raw.byteOffset, raw.byteLength)
  if (data.length < 16 || data.subarray(0, 8).toString('latin1') !== WL_MAGIC) {
    throw new Error('bad workload magic')
  }
  const repeat = data.readUInt32LE(8)
  const count = data.readUInt32LE(12)
  const cells = new Uint32Array(count)
  const offsets = new Uint32Array(count)
  const lengths = new Uint32Array(count)
  let at = 16
  let textBytes = 0
  let utf16Units = 0
  for (let index = 0; index < count; index++) {
    if (at + 8 > data.length) throw new Error('truncated case header')
    cells[index] = data.readUInt32LE(at)
    const length = data.readUInt32LE(at + 4)
    at += 8
    if (at + length > data.length) throw new Error('truncated case body')
    offsets[index] = at
    lengths[index] = length
    textBytes += length
    const text = data.toString('utf8', at, at + length)
    utf16Units += text.length
    at += length
  }
  if (at !== data.length) throw new Error('trailing bytes in workload')
  return { data, repeat, count, cells, offsets, lengths, textBytes, utf16Units }
}

export function decodeTexts(workload) {
  const texts = new Array(workload.count)
  for (let index = 0; index < workload.count; index++) {
    const at = workload.offsets[index]
    texts[index] = workload.data.toString('utf8', at, at + workload.lengths[index])
  }
  return texts
}

export function outputCapacity(workload) {
  let capacity = 0
  for (let index = 0; index < workload.count; index++) {
    const length = workload.lengths[index]
    capacity += length > 3 ? length : 3
  }
  return capacity
}

export function makeOutputHeader(count) {
  const header = Buffer.alloc(12)
  header.write(OUT_MAGIC, 0, 'latin1')
  header.writeUInt32LE(count, 8)
  return header
}

export function memorySnapshot() {
  try {
    const value = process.memoryUsage()
    return {
      rss_bytes: value.rss ?? null,
      heap_used_bytes: value.heapUsed ?? null,
      heap_total_bytes: value.heapTotal ?? null,
      external_bytes: value.external ?? null,
      array_buffers_bytes: value.arrayBuffers ?? null,
    }
  } catch {
    return null
  }
}

export function maxRssKiB() {
  try {
    const usage = process.resourceUsage()
    return usage.maxRSS ?? null
  } catch {
    return null
  }
}
