// SPDX-License-Identifier: AGPL-3.0-only
import { createMotionProcessor } from './motion_gpu.js';

const u64 = n => typeof n === 'bigint' && n >= 0n && n < (1n << 64n);

// FNV-1a, using two words to avoid a BigInt allocation per byte. The prime
// is 2^40 + 435; the low-word product fits exactly in a JS number.
function tag(bytes) {
  let hi = 0xcbf29ce4, lo = 0x84222325;
  for (let i = 0; i < bytes.length; i++) {
    lo = (lo ^ bytes[i]) >>> 0;
    const product = lo * 435;
    hi = (hi * 435 + (lo << 8) + Math.floor(product / 4294967296)) >>> 0;
    lo = product >>> 0;
  }
  return (BigInt(hi) << 32n) | BigInt(lo);
}

function requirePacket(ok) {
  if (!ok) throw Error('invalid OVT1 packet');
}

function patch(bytes, base) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  const end = bytes.length - 8;
  requirePacket(bytes.length >= 22 && bytes.length <= 20 + 2 * base.length);
  if (view.getUint32(0) !== 0x4f564431 || view.getBigUint64(4, true) !== tag(base) ||
      view.getBigUint64(end, true) !== tag(bytes.subarray(0, end))) throw Error('OVD1 checksum');
  const correction = new Uint8Array(base.length);
  let pos = 0, i = 12;
  while (i < end) {
    const first = bytes[i++];
    pos += first & 127;
    if (first >= 128) {
      const high = bytes[i++];
      requirePacket(high >= 1 && high <= 31);
      pos += high << 7;
    }
    requirePacket(i < end && bytes[i] !== 0 && pos < base.length);
    correction[pos++] = bytes[i++];
  }
  return correction;
}

function difference(raw, base) {
  const delta = new Uint8Array(base.length);
  for (let i = 0; i < base.length; i++) delta[i] = raw[i] - base[i];
  return delta;
}

function parse(packet, width, height, epoch, revision, last, prior, priorTag) {
  requirePacket(packet instanceof Uint8Array && packet.length >= 57 && packet.length <= 57 + prior.length);
  const view = new DataView(packet.buffer, packet.byteOffset, packet.length);
  requirePacket(view.getUint32(0) === 0x4f565431 && view.getBigUint64(4) === epoch &&
    view.getBigUint64(12) === revision && view.getBigUint64(20) === last &&
    view.getBigUint64(28) === last + 1n && view.getUint16(36) === width && view.getUint16(38) === height);
  if (view.getBigUint64(40, true) !== priorTag) throw Error('OVT1 reference checksum');
  const expected = view.getBigUint64(48, true);
  let cursor = 57;
  function take(n) {
    cursor += n;
    requirePacket(cursor <= packet.length);
    return packet.subarray(cursor - n, cursor);
  }
  const full = correction => ({ expected, regions: [{ x: 0, y: 0, width, height, dx: 0, dy: 0, correction }] });
  if (packet[56] === 1) return { expected, raw: new Uint8Array(take(prior.length)) };
  requirePacket(packet[56] === 0);
  const regions = [];
  for (let y = 0; y < height; y += 32) for (let x = 0; x < width; x += 32) {
    const op = take(1)[0];
    if (!op) continue;
    requirePacket(op <= 4);
    const w = Math.min(32, width - x), h = Math.min(32, height - y);
    let dx = 0, dy = 0, correction;
    if (op >= 3) {
      dx = view.getInt8(cursor++);
      dy = view.getInt8(cursor++);
      requirePacket(Math.abs(dx) <= 16 && Math.abs(dy) <= 16 && x + dx >= 0 && y + dy >= 0 &&
        x + dx + w <= width && y + dy + h <= height);
    }
    if (op !== 3) {
      const base = new Uint8Array(w * h * 4);
      for (let row = 0; row < h; row++) {
        const start = ((y + dy + row) * width + x + dx) * 4;
        base.set(prior.subarray(start, start + w * 4), row * w * 4);
      }
      if (op === 1) correction = difference(take(base.length), base);
      else {
        const length = view.getUint16(cursor);
        cursor += 2;
        correction = patch(take(length), base);
      }
    }
    regions.push({ x, y, width: w, height: h, dx, dy, correction });
  }
  requirePacket(cursor === packet.length);
  if (regions.length <= 4096) return { expected, regions };

  // One update must read a single immutable reference. Above the processor's
  // dispatch limit, express all displacements as a single in-place delta.
  const delta = new Uint8Array(prior.length);
  for (const { x, y, width: w, height: h, dx, dy, correction } of regions) {
    for (let row = 0; row < h; row++) {
      const dst = ((y + row) * width + x) * 4, src = dst + (dy * width + dx) * 4;
      for (let i = 0; i < w * 4; i++)
        delta[dst + i] = prior[src + i] - prior[dst + i] + (correction?.[row * w * 4 + i] ?? 0);
    }
  }
  return full(delta);
}

/** One authenticated stream per grant. Await seed(sequence, rgba) or
 * apply(sequence, packet) for verified RGBA8 copies. Pass {copy:false} as
 * the third argument to skip the return copy. Await present(canvas) for the
 * latest verified resident frame on an exclusive, exact-size WebGPU canvas.
 * Close immediately on grant change, including while idle.
 * OVT1 checksums detect reconstruction errors; authenticate inputs upstream. */
export async function motionWireReceiver({ width, height, epoch, revision, canView }) {
  if (!u64(epoch) || !u64(revision) || typeof canView !== 'function') throw TypeError('motion grant');
  const processor = await createMotionProcessor({ width, height });
  let last = 0n, prior, priorTag, resident, backend, busy = false, closed = false;
  function close() {
    closed = true;
    prior = resident = undefined;
    processor.close();
  }
  function checkGrant() {
    if (closed) throw Error('receiver closed');
    let allowed = false;
    try { allowed = canView() === true; }
    finally { if (!allowed) close(); }
    if (closed) throw Error('motion grant withdrawn');
  }
  async function present(canvas) {
    if (busy) throw Error('receiver busy');
    busy = true;
    try {
      checkGrant();
      if (!resident) throw Error('verified resident frame required');
      await processor.present(canvas, resident, checkGrant);
      checkGrant();
    } finally { busy = false; }
  }
  async function receive(sequence, bytes, seed, { copy = true } = {}) {
    if (busy) throw Error('receiver busy');
    busy = true;
    try {
      checkGrant();
      if (!u64(sequence) || sequence <= last || (!seed && (!prior || sequence !== last + 1n)))
        throw Error('motion sequence');
      let pixels, expected, ref;
      const plan = seed ? undefined : parse(bytes, width, height, epoch, revision, last, prior, priorTag);
      if (seed || plan.raw) {
        if (seed && (!(bytes instanceof Uint8Array) || bytes.length !== width * height * 4)) throw TypeError('motion seed');
        pixels = seed ? new Uint8Array(bytes) : plan.raw;
        expected = tag(pixels);
        if (!seed && expected !== plan.expected) throw Error('OVT1 output checksum');
        resident = undefined;
        ref = await processor.seed(pixels);
      } else {
        // A rejected readback may have advanced the processor. Restore only
        // the last verified image before attempting another update.
        if (!resident || backend !== processor.backend) {
          resident = await processor.seed(prior);
          checkGrant();
        }
        expected = plan.expected;
        if (!plan.regions.length) {
          if (priorTag !== expected) throw Error('OVT1 output checksum');
          pixels = prior;
          ref = resident;
          await Promise.resolve();
        } else {
          const shadow = { ref: resident, pixels: prior };
          resident = undefined;
          ref = await processor.update(plan.regions);
          checkGrant();
          pixels = await processor.readback(ref, shadow);
          if (tag(pixels) !== expected) throw Error('OVT1 output checksum');
        }
      }
      checkGrant();
      prior = pixels;
      priorTag = expected;
      last = sequence;
      resident = ref;
      backend = processor.backend;
      if (copy) return pixels.slice();
    } finally { busy = false; }
  }
  return {
    get backend() { return processor.backend; },
    seed: (sequence, rgba, options) => receive(sequence, rgba, true, options),
    apply: (sequence, packet, options) => receive(sequence, packet, false, options),
    present,
    close,
  };
}
