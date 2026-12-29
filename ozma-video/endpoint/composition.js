// SPDX-License-Identifier: AGPL-3.0-only

const maxPixels = 16 * 1024 * 1024;
const positive = n => Number.isSafeInteger(n) && n > 0 && n <= 8192;
const counter = n => typeof n === 'bigint' && n >= 0n && n <= 0xffffffffffffffffn;

function grant({ revision = 0n, canView, expiresAt }) {
  if (!counter(revision) || typeof canView !== 'function' ||
      (expiresAt !== undefined && !Number.isSafeInteger(expiresAt))) throw new TypeError('grant');
  return { revision, canView, expiresAt, sequence: -1n, revoked: false };
}

// Exclusive, fixed-size output canvas. Layout is back to front. expiresAt is
// an optional Unix millisecond deadline. Call tick() on external policy changes.
// A renewed grant requires an explicit revision on every subsequent push.
export function compositor({ canvas, layout }) {
  const { width, height } = canvas;
  if (!positive(width) || !positive(height) || width * height > maxPixels ||
      !Array.isArray(layout) || !layout.length || layout.length > 32) throw new RangeError('layout');
  const slots = new Map();
  let pixels = 0;
  for (const entry of layout) {
    const { id, x, y, width: w, height: h } = entry;
    if (!(typeof id === 'string' && id.length && id.length <= 256 ||
          Number.isSafeInteger(id) && id >= 0 || counter(id)) || slots.has(id)) throw new TypeError('publication id');
    if (!Number.isSafeInteger(x) || !Number.isSafeInteger(y) || x < 0 || y < 0 ||
        !positive(w) || !positive(h) || x + w > width || y + h > height ||
        (pixels += w * h) > maxPixels) throw new RangeError('placement');
    slots.set(id, { x, y, w, h, ...grant(entry) });
  }
  const output = canvas.getContext('2d');
  if (!output) throw new Error('2d canvas required');
  let closed = false, timer, checking = false;

  function discard(slot) {
    if (slot.image) {
      slot.image.width = 0;
      slot.image = undefined;
    }
    slot.revoked = true;
  }

  function close() {
    if (closed) return;
    closed = true;
    clearTimeout(timer);
    for (const slot of slots.values()) discard(slot);
    slots.clear();
    output.clearRect(0, 0, canvas.width, canvas.height);
  }

  function check(target) {
    if (canvas.width !== width || canvas.height !== height) return close();
    checking = true;
    try {
      for (const slot of slots.values()) {
        if (slot.revoked || (!slot.image && slot !== target)) continue;
        let allowed = false;
        const { canView } = slot;
        try { allowed = canView() === true; } catch { /* deny only this publication */ }
        if (!allowed || Date.now() >= slot.expiresAt) discard(slot);
      }
    } finally { checking = false; }
  }

  function paint() {
    if (closed) return;
    clearTimeout(timer);
    output.clearRect(0, 0, width, height);
    let next = Infinity;
    for (const slot of slots.values()) {
      if (!slot.image) continue;
      if (Date.now() >= slot.expiresAt) { discard(slot); continue; }
      output.drawImage(slot.image, slot.x, slot.y);
      next = Math.min(next, slot.expiresAt ?? Infinity);
    }
    if (next !== Infinity) timer = setTimeout(tick, Math.min(0x7fffffff, Math.max(0, next - Date.now())));
  }

  function tick() {
    if (closed || checking) return;
    check();
    paint();
  }

  function push(id, sequence, source, revision = 0n) {
    if (closed || checking) return false;
    const slot = slots.get(id);
    check(slot);
    try {
      if (!slot || slot.revoked || revision !== slot.revision || !counter(sequence) ||
          sequence <= slot.sequence) return false;
      const { w, h } = slot;
      if (!slot.image) {
        const image = canvas.ownerDocument?.createElement('canvas') ?? new OffscreenCanvas(w, h);
        image.width = w;
        image.height = h;
        slot.image = image;
      }
      // The decoder may close the borrowed source as soon as push returns.
      const ctx = slot.image.getContext('2d');
      ctx.clearRect(0, 0, w, h);
      ctx.drawImage(source, 0, 0, w, h);
      slot.sequence = sequence;
    } finally { paint(); }
    return !slot.revoked;
  }

  function revoke(id) {
    const slot = slots.get(id);
    if (!slot || slot.revoked) return false;
    discard(slot);
    tick();
    return true;
  }

  function renew(id, options) {
    const slot = slots.get(id);
    if (!slot || checking) return false;
    const updated = grant(options);
    if (updated.revision <= slot.revision) return false;
    discard(slot);
    Object.assign(slot, updated);
    tick();
    return true;
  }

  output.clearRect(0, 0, width, height);
  return { push, revoke, renew, tick, close };
}
