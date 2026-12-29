// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash, webcrypto } from 'node:crypto';
import { referenceStore } from './references.js';

globalThis.crypto ??= webcrypto;
const pixels = Uint8Array.of(1, 2, 3, 255, 4, 5, 6, 255);
const digest = createHash('sha256').update(pixels).digest('hex');
const frame = { id: 'a', epoch: 1n, revision: 2n, sequence: 3n, width: 2, height: 1 };
const input = { ...frame, pixels };
const request = { ...frame, id: 'b', digest };
const grant = id => ({ id, scope: 'room', epoch: 1n, revision: 2n,
  expiresAt: 100, canProduce: () => true, canView: () => true });
const store = (opts = {}) => referenceStore({ publications: ['a', 'b', 'c'].map(grant),
  clock: () => 10, ...opts });

test('actual RGBA view is snapshotted before hashing; known digest hits synchronously', async () => {
  const s = store();
  const view = new Uint8ClampedArray(12).subarray(2, 10);
  view.set(pixels);
  const pending = s.advertise({ ...input, pixels: view, digest: 'fake' });
  view.fill(0);
  assert.equal(s.lookup(request), null);
  const ad = await pending;
  assert.deepEqual(ad, { ...frame, digest });
  assert.deepEqual(s.lookup(request), ad);
  for (const change of [{ digest: '0'.repeat(64) }, { width: 1, height: 2 },
    { epoch: 2n }, { revision: 1n }, { id: 'a', sequence: 4n }, { id: 'unknown' }]) {
    assert.equal(s.lookup({ ...request, ...change }), null);
  }
  for (const change of [{ sequence: 2n }, { revision: 1n }, { epoch: 0n }, { id: 'c' }])
    assert.equal(s.resolve(request, { ...ad, ...change }), null);
  const out = s.resolve(request, structuredClone(ad));
  assert.deepEqual(out, pixels);
  out.fill(0);
  assert.equal(s.resolve(request, ad), null);
  assert.deepEqual(s.resolve({ ...request, sequence: 4n }, ad), pixels);
});

test('scope and explicit grants on both publications fence reuse', async () => {
  const s = store({ publications: [grant('a'), { ...grant('b'), scope: 'other' }] });
  const ad = await s.advertise(input);
  assert.equal(s.lookup(request), null);
  assert.equal(s.resolve(request, ad), null);
  for (const id of ['a', 'b']) for (const key of ['canProduce', 'canView']) {
    let permitted = true;
    const pubs = ['a', 'b'].map(grant);
    pubs.find(g => g.id === id)[key] = () => permitted;
    const r = store({ publications: pubs });
    const source = await r.advertise(input);
    assert.ok(r.lookup(request));
    permitted = false;
    assert.equal(r.resolve(request, source), null);
    permitted = true;
    assert.equal(r.lookup(request), null);
  }
  for (const canProduce of [() => 1, async () => true, () => { throw Error(); }]) {
    const r = store({ publications: [{ ...grant('a'), canProduce }] });
    assert.equal(await r.advertise(input), null);
  }
});

test('epoch changes, renewals, concurrent hashes and close fence late completions', async () => {
  const s = store();
  const old = s.advertise(input);
  const next = s.advertise({ ...input, sequence: 4n });
  assert.equal(await old, null);
  assert.ok(await next);
  assert.equal(s.renew(grant('a')), false);
  assert.equal(s.renew({ ...grant('a'), revision: 3n }), true);
  assert.equal(await s.advertise({ ...input, sequence: 5n }), null);
  assert.equal(await s.advertise({ ...input, revision: 3n }), null);
  const late = s.advertise({ ...input, revision: 3n, sequence: 5n });
  assert.ok(s.renew({ ...grant('a'), revision: 4n, epoch: 2n }));
  assert.equal(await late, null);
  assert.ok(await s.advertise({ ...input, revision: 4n, epoch: 2n, sequence: 0n }));
  assert.equal(s.renew({ ...grant('a'), revision: 5n }), false);
  const closing = s.advertise({ ...input, id: 'c' });
  s.close();
  assert.equal(await closing, null);
  assert.equal(s.lookup(request), null);
});

test('entry and byte eviction preserve replay fences and bound pending work', async () => {
  for (const opts of [{ maxEntries: 1 }, { maxBytes: 8 }]) {
    const s = store(opts);
    const first = s.advertise(input);
    const other = { ...input, id: 'c' };
    assert.equal(await s.advertise(other), null);
    const ad = await first;
    assert.ok(await s.advertise(other));
    assert.equal(s.resolve(request, ad), null);
    assert.equal(s.lookup(request).id, 'c');
    assert.equal(await s.advertise(input), null);
  }
  assert.equal(await store({ maxBytes: 7 }).advertise(input), null);
  assert.equal(await store().advertise({ ...input, pixels: pixels.slice(1) }), null);
  assert.throws(() => store({ maxEntries: 0 }));
  assert.throws(() => store({ publications: [grant('a'), grant('a')] }));
});

test('expiry, revocation and permission loss during hashing invalidate hints', async () => {
  let now = 99, allowed = true;
  const s = store({ clock: () => now });
  const ad = await s.advertise(input);
  assert.ok(s.lookup(request));
  now = 100;
  assert.equal(s.resolve(request, ad), null);
  s.tick();
  assert.equal(s.revoke('a'), false);
  const r = store({ publications: [{ ...grant('a'), canView: () => allowed }, grant('b')] });
  const pending = r.advertise(input);
  allowed = false;
  assert.equal(await pending, null);
  const t = store();
  const late = t.advertise(input);
  assert.ok(t.revoke('a'));
  assert.equal(await late, null);
  assert.equal(t.lookup(request), null);
});
