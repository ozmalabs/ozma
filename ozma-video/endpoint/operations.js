// SPDX-License-Identifier: AGPL-3.0-only
// One authenticated transport message per operation. Big endian: OVO1, kind:u8,
// epoch/base/next:u64, x/y/width/height:u16, payload length:u32, payload.
const MAGIC = 0x4f564f31, HEADER = 41, MAX_SIDE = 8192, MAX_RGBA = 64 * 1024 * 1024;
const kinds = ['seed', 'replace', 'residual'];

function rectangle(x, y, width, height) {
  const size = width * height * 4;
  if (![x, y, width, height].every(Number.isInteger) || x < 0 || y < 0 ||
      width < 1 || height < 1 || x + width > MAX_SIDE || y + height > MAX_SIDE ||
      size > MAX_RGBA) throw RangeError('invalid RGBA rectangle');
  return size;
}

function validate({kind, epoch, base, next, x, y, width, height, data}) {
  const size = rectangle(x, y, width, height);
  if (!kinds.includes(kind) || !(data instanceof Uint8Array) ||
      ![epoch, base, next].every(n => typeof n === 'bigint' && n >= 0n && n < (1n << 64n)))
    throw TypeError('invalid operation');
  if (kind === 'seed' ? base !== 0n || x || y : next !== base + 1n)
    throw RangeError('invalid operation dependency');
  if (kind === 'residual') {
    // Reconstruction checks the reference, checksum and edit stream.
    if (data.length && (data.length < 22 || data.length > 20 + 2 * size ||
        new DataView(data.buffer, data.byteOffset, 4).getUint32(0) !== 0x4f564431))
      throw RangeError('invalid OVD1 packet');
  } else if (data.length !== size) throw RangeError('invalid RGBA length');
}

export function encodeOperation({kind, epoch, base = 0n, next, x = 0, y = 0, width, height, data}) {
  validate({kind, epoch, base, next, x, y, width, height, data});
  const bytes = new Uint8Array(HEADER + data.length);
  const view = new DataView(bytes.buffer);
  view.setUint32(0, MAGIC);
  view.setUint8(4, kinds.indexOf(kind));
  view.setBigUint64(5, epoch);
  view.setBigUint64(13, base);
  view.setBigUint64(21, next);
  view.setUint16(29, x);
  view.setUint16(31, y);
  view.setUint16(33, width);
  view.setUint16(35, height);
  view.setUint32(37, data.length);
  bytes.set(data, HEADER);
  return bytes;
}

function decode(bytes) {
  if (!(bytes instanceof Uint8Array) || bytes.length < HEADER || bytes.length > HEADER + 20 + 2 * MAX_RGBA)
    throw RangeError('invalid operation size');
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  if (view.getUint32(0) !== MAGIC || view.getUint32(37) !== bytes.length - HEADER)
    throw RangeError('invalid operation framing');
  const op = {
    kind: kinds[view.getUint8(4)], epoch: view.getBigUint64(5),
    base: view.getBigUint64(13), next: view.getBigUint64(21),
    x: view.getUint16(29), y: view.getUint16(31),
    width: view.getUint16(33), height: view.getUint16(35), data: bytes.subarray(HEADER)
  };
  validate(op);
  return op;
}

export function operationReceiver({Reconstruction, width, height, canView, onRefresh = () => {}, onPicture}) {
  rectangle(0, 0, width, height);
  if (![Reconstruction, canView, onRefresh, onPicture].every(f => typeof f === 'function'))
    throw TypeError('missing operation receiver callback');
  let ref, epoch, sequence, closed = false, busy = false;

  function close() {
    if (closed) return;
    closed = true;
    ref?.free();
    ref = undefined;
  }

  function allowed() {
    try { if (!closed && canView() === true && !closed) return true; }
    catch { /* A failed guard ends this grant. */ }
    close();
    return false;
  }

  function apply(op) {
    const {kind, base, next, x, y, width: w, height: h, data} = op;
    if (kind === 'seed') {
      if (width !== w || height !== h) throw RangeError('incomplete seed');
      if (epoch !== op.epoch) {
        const candidate = new Reconstruction(width, height);
        try { candidate.seed(next, data); }
        catch (error) { candidate.free(); throw error; }
        ref?.free();
        ref = candidate;
        epoch = op.epoch;
      } else ref.seed(next, data);
    } else {
      if (epoch !== op.epoch || sequence !== base || x + w > width || y + h > height)
        throw RangeError('missing reference or invalid region');
      ref[kind](base, next, x, y, w, h, data);
    }
    sequence = next;
    return ref.pixels();
  }

  function receive(bytes) {
    if (closed || busy) return false;
    busy = true;
    try {
      if (!allowed()) return false;
      let pixels;
      try {
        const op = decode(bytes);
        if (ref && (op.epoch < epoch || (op.epoch === epoch && op.next <= sequence))) return false;
        pixels = apply(op);
      } catch {
        if (allowed()) onRefresh();
        return false;
      }
      if (!allowed()) return false;
      onPicture({epoch, sequence, pixels});
      return true;
    } finally { busy = false; }
  }
  return {receive, close};
}
