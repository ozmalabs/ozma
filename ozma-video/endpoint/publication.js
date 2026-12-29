// SPDX-License-Identifier: AGPL-3.0-only

const label = s => typeof s === 'string' && s.length <= 256 && s.trim().length > 0;
const tick = n => typeof n === 'bigint' && n >= 0n && n <= 0xffffffffffffffffn;
const limit = (n, max) => Number.isSafeInteger(n) && n > 0 && n <= max;
const sha256 = s => typeof s === 'string' && /^[0-9a-f]{64}$/.test(s);
const errorBound=n=>Number.isInteger(n)&&n>=0&&n<=255;
const domain = (a, b) => a.publication === b.publication && a.scope === b.scope && a.epoch === b.epoch;
const matches = (a, b) => domain(a, b) &&
  (b.observation === undefined || a.observation === b.observation) &&
  (b.representation === undefined || a.representation === b.representation);

// Construct privately from session policy. Only trusted capture/decoder code may
// offer packed RGBA8 snapshots and assign source ticks. A digest authenticates
// neither provenance nor time. Replace the catalogue on session/epoch change.
export function publicationCatalogue({ bindings, maxEntries = 64, maxBytes = 64 * 1024 * 1024 }) {
  if (!limit(maxEntries, 256) || !limit(maxBytes, 64 * 1024 * 1024) ||
      !Array.isArray(bindings) || !limit(bindings.length, maxEntries))
    throw new RangeError('publication limits');
  const slots = [];
  for (const { publication, observation, representation, scope, epoch, contract,
    width, height, maxError, canProduce, canView } of bindings) {
    if (![publication, observation, representation, scope].every(label) || !tick(epoch) ||
        !['exact', 'approximate'].includes(contract) || !limit(width, 8192) ||
        !limit(height, 8192) || width * height * 4 > maxBytes ||
        (contract==='approximate'&&!errorBound(maxError))||
        typeof canProduce !== 'function' || typeof canView !== 'function')
      throw new TypeError('publication binding');
    const binding = Object.freeze({ publication, observation, representation, scope, epoch,
      contract, width, height, ...(contract==='approximate'?{maxError}:{}) });
    if (slots.some(s => matches(s.binding, binding))) throw new TypeError('duplicate binding');
    slots.push({ binding, canProduce, canView, last: -1n, ready: null, withdrawn: false });
  }
  let bytes = 0, pending = 0, checking = false;

  function drop(s) {
    if (s.ready) bytes -= s.ready.pixels.length;
    s.ready = null;
  }

  // Omit both optional selectors to retire the whole publication in this domain.
  function withdraw({ publication, scope, epoch, observation, representation }) {
    const key = { publication, scope, epoch, observation, representation };
    let count = 0;
    for (const s of slots) if (!s.withdrawn && matches(s.binding, key)) {
      s.withdrawn = true;
      drop(s);
      count++;
    }
    return count;
  }

  function allowed(s) {
    if (checking || s.withdrawn) return false;
    const { canProduce, canView, binding } = s;
    checking = true;
    try {
      if (canProduce(binding) === true && canView(binding) === true && !s.withdrawn) return true;
    } catch { /* deny */ }
    finally { checking = false; }
    withdraw(binding);
    return false;
  }

  // One latest tick per independent observation/representation. Pending and
  // ready snapshots share the byte budget; a superseded hash retains its charge
  // until settlement. No queue, eviction of other observations or tick rollback.
  async function offer({ publication, observation, representation, scope, epoch,
    sourceTick, pixels, digest }) {
    if (!label(observation) || !label(representation) || !tick(sourceTick) ||
        (digest !== undefined && !sha256(digest)) || pending >= maxEntries) return null;
    const key = { publication, observation, representation, scope, epoch };
    const s = slots.find(slot => matches(slot.binding, key));
    if (!s || sourceTick <= s.last || !allowed(s)) return null;
    const size = s.binding.width * s.binding.height * 4;
    if (!(pixels instanceof Uint8Array || pixels instanceof Uint8ClampedArray) ||
        pixels.length !== size || bytes + (s.ready ? 0 : size) > maxBytes) return null;
    const copy = new Uint8Array(pixels);
    drop(s);
    s.last = sourceTick;
    bytes += size;
    pending++;
    try {
      const hash = await globalThis.crypto.subtle.digest('SHA-256', copy);
      const verified = Array.from(new Uint8Array(hash), b => b.toString(16).padStart(2, '0')).join('');
      if (s.last !== sourceTick || (digest !== undefined && digest !== verified) || !allowed(s))
        return null;
      const metadata = Object.freeze({ ...s.binding, sourceTick, digest: verified });
      s.ready = { metadata, pixels: copy };
      return metadata;
    } catch { return null; }
    finally {
      pending--;
      if (s.ready?.pixels !== copy) bytes -= size;
    }
  }

  // Trusted binding order breaks ties. Exact requires a known target digest;
  // approximate is a separate opt-in contract, still at the requested tick.
  function select({ publication, scope, epoch, observation, representation,
    sourceTick, contract, width, height, digest, tolerance }) {
    if (!tick(sourceTick) || ((contract === 'exact' || digest !== undefined) && !sha256(digest)))
      return null;
    const key = { publication, scope, epoch, observation, representation };
    for (const s of slots) {
      const m = s.ready?.metadata;
      if (m && matches(m, key) && m.sourceTick === sourceTick && m.contract === contract &&
          (contract==='exact'||(errorBound(tolerance)&&m.maxError<=tolerance))&&
          m.width === width && m.height === height && (digest === undefined || digest === m.digest) &&
          allowed(s)) return { ...m, pixels: s.ready.pixels.slice() };
    }
    return null;
  }

  return Object.freeze({ offer, select, withdraw });
}
