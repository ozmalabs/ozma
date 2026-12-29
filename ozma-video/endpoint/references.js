// SPDX-License-Identifier: AGPL-3.0-only

const counter = n => typeof n === 'bigint' && n >= 0n && n <= 0xffffffffffffffffn;
const label = s => typeof s === 'string' && s.length <= 256 && s.trim().length > 0;
const bounded = (n, max) => Number.isSafeInteger(n) && n > 0 && n <= max;

function grant({ id, scope, epoch, revision, expiresAt, canProduce, canView }) {
  if (!label(id) || !label(scope) || !counter(epoch) || !counter(revision) ||
      !Number.isSafeInteger(expiresAt) || typeof canProduce !== 'function' ||
      typeof canView !== 'function') throw new TypeError('reference grant');
  return { id, scope, epoch, revision, expiresAt, canProduce, canView, last: -1n, revoked: false };
}

// One store per receiver. Bind existing publications to trusted local grants.
// scope names the entire sharing domain. Both callbacks must explicitly permit
// reuse. Call tick on policy changes; expiry is also checked on every use.
// One latest packed RGBA8 snapshot per publication. Pending hashes have a
// separate budget of the same size; saturation is an immediate miss.
export function referenceStore({ publications, maxEntries = 8, maxBytes = 64 * 1024 * 1024,
  clock = Date.now }) {
  if (!Array.isArray(publications) || !bounded(publications.length, 256) ||
      !bounded(maxEntries, 256) || !bounded(maxBytes, 64 * 1024 * 1024) ||
      typeof clock !== 'function') throw new RangeError('reference limits');
  const grants = new Map(), cache = new Map();
  for (const options of publications) {
    const g = grant(options);
    if (grants.has(g.id)) throw new TypeError('duplicate publication');
    grants.set(g.id, g);
  }
  let bytes = 0, pending = 0, pendingBytes = 0, checking = false;

  function drop(id) {
    const entry = cache.get(id);
    if (entry) bytes -= entry.pixels.length;
    cache.delete(id);
  }

  function revoke(id) {
    const g = grants.get(id);
    if (!g || g.revoked) return false;
    g.revoked = true;
    drop(id);
    return true;
  }

  function current(g) {
    return grants.get(g.id) === g && !g.revoked && clock() < g.expiresAt;
  }

  function allowed(g) {
    if (checking) return false;
    const { canProduce, canView } = g;
    checking = true;
    try {
      if (current(g) && canProduce() === true && canView() === true && current(g)) return true;
    } catch { /* fail closed */ }
    finally { checking = false; }
    if (grants.get(g.id) === g) revoke(g.id);
    return false;
  }

  function target({ id, epoch, revision, sequence, width, height }) {
    const g = grants.get(id);
    return g && g.epoch === epoch && g.revision === revision && counter(sequence) &&
      bounded(width, 8192) && bounded(height, 8192) && width * height * 4 <= maxBytes &&
      allowed(g) && sequence > g.last ? g : null;
  }

  async function advertise({ id, epoch, revision, sequence, width, height, pixels }) {
    const frame = { id, epoch, revision, sequence, width, height };
    if (!bounded(width, 8192) || !bounded(height, 8192)) return null;
    const size = width * height * 4;
    if (!(pixels instanceof Uint8Array || pixels instanceof Uint8ClampedArray) ||
        pixels.length !== size || pending >= maxEntries || pendingBytes + size > maxBytes) return null;
    const g = target(frame);
    if (!g || pixels.length !== size) return null;
    const copy = new Uint8Array(pixels);
    g.last = sequence;
    drop(id);
    pending++;
    pendingBytes += size;
    try {
      const hash = await globalThis.crypto.subtle.digest('SHA-256', copy);
      if (!allowed(g) || g.last !== sequence) return null;
      const digest = Array.from(new Uint8Array(hash), b => b.toString(16).padStart(2, '0')).join('');
      const ad = Object.freeze({ ...frame, digest });
      while (cache.size >= maxEntries || bytes + size > maxBytes) drop(cache.keys().next().value);
      cache.set(id, { ad, pixels: copy });
      bytes += size;
      return ad;
    } catch { return null; }
    finally { pending--; pendingBytes -= size; }
  }

  // Supply a known digest and the intended destination frame. No query,
  // hashing or waiting on a miss. A hit is only a hint until resolve succeeds.
  function find(frame, source) {
    const dst = target(frame);
    if (!dst || typeof frame.digest !== 'string' || frame.digest.length !== 64) return null;
    for (const entry of cache.values()) {
      const { ad } = entry;
      const src = grants.get(ad.id);
      if (src === dst || src.scope !== dst.scope || ad.digest !== frame.digest ||
          ad.width !== frame.width || ad.height !== frame.height) continue;
      if (source && Object.keys(ad).some(key => source[key] !== ad[key])) continue;
      if (allowed(src) && current(dst) && frame.sequence > dst.last && cache.get(ad.id) === entry)
        return entry;
    }
    return null;
  }

  return {
    advertise,
    lookup(frame) { return find({ ...frame })?.ad ?? null; },
    // Consume the destination sequence only on success. Return an owned copy.
    resolve(frame, source) {
      if (!source) return null;
      frame = { ...frame };
      const entry = find(frame, { ...source });
      if (!entry) return null;
      grants.get(frame.id).last = frame.sequence;
      drop(frame.id);
      return entry.pixels.slice();
    },
    renew(options) {
      const next = grant(options), old = grants.get(next.id);
      if (!old || next.epoch < old.epoch || next.revision <= old.revision) return false;
      if (next.epoch === old.epoch) next.last = old.last;
      drop(next.id);
      grants.set(next.id, next);
      return true;
    },
    tick() { for (const g of grants.values()) allowed(g); },
    revoke,
    close() { cache.clear(); grants.clear(); bytes = 0; }
  };
}
