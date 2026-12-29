// SPDX-License-Identifier: AGPL-3.0-only
import { hybridReceiver } from './hybrid.js';

// A corrected picture proves a different path from a direct decode. Never
// promote an OVO1 seed (also accepted by hybridReceiver) into codec evidence.
function sample(bytes, width, height) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 68) return;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  if (view.getUint32(0) !== 0x4f564331 || view.getUint16(24) !== width ||
      view.getUint16(26) !== height) return;
  return {codec:bytes[4], profile:view.getUint16(6), width, height,
    corrected:view.getUint32(32) !== 0, error:bytes[5]};
}

function key(query) {
  if (!query) return;
  const {codec, profile=0, width, height, corrected=false, error=0} = query;
  if (![codec, profile, width, height, error].every(Number.isInteger) ||
      typeof corrected !== 'boolean') return;
  return [codec, profile, width, height, corrected, error].join(':');
}

// One ledger per decoder environment. Use trusted, representative OVC1 samples;
// a match says nothing about other bitstreams or the sender's quality claim.
// Start probe in the background. Only a synchronous true from lookup permits
// selecting this path; keep verifying every live picture in hybridReceiver.
export function decoderProfiles({Reconstruction, decode, capacity=32, ttlMs=60000,
  now=()=>performance.now()}) {
  if (typeof Reconstruction !== 'function' || typeof now !== 'function' ||
      (decode !== undefined && typeof decode !== 'function')) throw TypeError('invalid decoder callbacks');
  if (!Number.isSafeInteger(capacity) || capacity < 1 || capacity > 1024 ||
      !Number.isSafeInteger(ttlMs) || ttlMs < 1) throw RangeError('invalid evidence bounds');
  const entries = new Map();
  let active, closed = false;

  function lookup(query) {
    const id = key(query), recorded = entries.get(id);
    if (recorded === undefined) return false;
    const age = now() - recorded;
    if (age >= 0 && age < ttlMs) return true;
    entries.delete(id);
    return false;
  }

  function invalidate(query) {
    const id = key(query);
    if (query === undefined) entries.clear();
    else entries.delete(id);
    if (active && (query === undefined || active.id === id)) {
      active.cancelled = true;
      active.receiver.close();
    }
  }

  // One in flight, no queue. Even a cancelled decoder occupies its slot until
  // it settles, so repeated invalidations cannot accumulate stalled decodes.
  async function probe({bytes, width, height, maxError=0}) {
    if (closed || active) return false;
    const id = key(sample(bytes, width, height));
    if (!id) return false;
    entries.delete(id);
    try {
      const receiver = hybridReceiver({Reconstruction, decode, width, height, maxError,
        canView:()=>!closed, onFrame:()=>{}});
      active = {id, receiver};
      if (!await receiver.receive(bytes)) return false;
      const recorded = now();
      if (active.cancelled || closed || !Number.isFinite(recorded)) return false;
      if (entries.size >= capacity) entries.delete(entries.keys().next().value);
      entries.set(id, recorded);
      return true;
    } catch { return false; }
    finally {
      active?.receiver.close();
      active = undefined;
    }
  }

  function close() {
    closed = true;
    invalidate();
  }
  return {probe, lookup, invalidate, close};
}
