// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash, webcrypto } from 'node:crypto';
import { publicationCatalogue } from './publication.js';

globalThis.crypto ??= webcrypto;
const domain = { publication: 'stage', scope: 'room', epoch: 3n };
const pixels = Uint8Array.of(1, 2, 3, 255);
const digest = createHash('sha256').update(pixels).digest('hex');
const key = { ...domain, observation: 'local', representation: 'full' };
const binding = { ...key, contract: 'exact', width: 1, height: 1,
  canProduce: () => true, canView: () => true };
const frame = { ...key, sourceTick: 4n, pixels };
const request = { ...domain, sourceTick: 4n, contract: 'exact', width: 1, height: 1, digest };
const remote = { ...binding, observation: 'remote' };
const preview = { ...binding, representation: 'preview', contract: 'approximate',maxError:7 };

test('ready-only snapshots: verify actual view, isolate output and require full exact contract', async () => {
  const policy = { ...binding };
  const c = publicationCatalogue({ bindings: [policy] });
  policy.scope = 'another';
  const view = new Uint8ClampedArray(8).subarray(4);
  view.set(pixels);
  const pending = c.offer({ ...frame, pixels: view });
  view.fill(0);
  assert.equal(c.select(request), null);
  const metadata = await pending;
  assert.deepEqual(metadata, { ...key, ...request });
  assert.ok(Object.isFrozen(metadata));
  c.select(request).pixels.fill(0);
  assert.deepEqual(c.select(request), { ...metadata, pixels });
  for (const change of [{ publication: 'other' }, { scope: 'other' }, { epoch: 2n },
    { sourceTick: 3n }, { sourceTick: 5n }, { observation: 'remote' }, { representation: 'bad' },
    { width: 2 }, { height: 2 }, { digest: '0'.repeat(64) }, { digest: undefined },
    { contract: undefined }, { contract: 'approximate' }])
    assert.equal(c.select({ ...request, ...change }), null);
});

test('unbound offers, replay and mismatched digest cannot publish', async () => {
  const c = publicationCatalogue({ bindings: [binding] });
  for (const change of [{ publication: 'bad' }, { observation: undefined }, { scope: 'bad' },
    { representation: undefined }, { epoch: 4n }, { sourceTick: 1 }, { sourceTick: 1n << 64n },
    { pixels: pixels.slice(1) }, { digest: 'bad' }])
    assert.equal(await c.offer({ ...frame, ...change }), null);
  assert.equal(await c.offer({ ...frame, digest: '0'.repeat(64) }), null);
  assert.equal(c.select(request), null);
  assert.equal(await c.offer(frame), null);
  assert.ok(await c.offer({ ...frame, sourceTick: 5n, digest }));
  assert.equal(await c.offer(frame), null);
});

test('independent observations, explicit approximation and selective withdrawal', async () => {
  const c = publicationCatalogue({ bindings: [binding, remote, preview] });
  const approx = { ...request, contract: 'approximate', digest: undefined,tolerance:7 };
  await c.offer({ ...frame, representation: 'preview', contract: 'exact' });
  assert.equal(c.select(request), null);
  assert.equal(c.select(approx).representation, 'preview');
  assert.equal(c.select({...approx,tolerance:6}),null);
  assert.equal(c.select({...approx,tolerance:undefined}),null);
  assert.equal(c.select({ ...approx, digest: '0'.repeat(64) }), null);
  await c.offer({ ...frame, observation: 'remote' });
  const local = c.offer(frame);
  assert.equal(c.select(request).observation, 'remote');
  await local;
  assert.equal(c.select(request).observation, 'local');
  assert.equal(c.withdraw({ ...domain, epoch: 2n }), 0);
  assert.equal(c.withdraw(key), 1);
  assert.equal(c.select(request).observation, 'remote');
  assert.ok(c.select(approx));
  assert.equal(c.withdraw({ ...domain, observation: 'local' }), 1);
  assert.equal(c.select(approx), null);
  assert.ok(c.select(request));
  assert.equal(c.withdraw(domain), 1);
  assert.equal(c.select(request), null);
});

test('permissions checked on admission, completion and reuse; denial retires only that binding', async () => {
  for (const permission of ['canProduce', 'canView']) {
    let permit = () => 1;
    const make = () => publicationCatalogue({ bindings: [{ ...binding, [permission]: () => permit() }, remote] });
    assert.equal(await make().offer(frame), null);
    permit = () => true;
    const c = make(), pending = c.offer(frame);
    permit = () => { throw Error('expired'); };
    assert.equal(await pending, null);
    permit = () => true;
    const d = make();
    await d.offer(frame);
    await d.offer({ ...frame, observation: 'remote' });
    permit = () => false;
    assert.equal(d.select(request).observation, 'remote');
    permit = () => true;
    assert.equal(await d.offer({ ...frame, sourceTick: 5n }), null);
  }
});

test('superseded and withdrawn work cannot reappear or escape the shared budget', async () => {
  const c = publicationCatalogue({ bindings: [binding, remote], maxBytes: 8 });
  const first = c.offer(frame);
  const next = c.offer({ ...frame, sourceTick: 5n });
  const other = { ...frame, observation: 'remote' };
  const saturated = c.offer(other);
  assert.equal(await first, null);
  assert.ok(await next);
  assert.equal(await saturated, null);
  assert.equal(c.select(request), null);
  assert.ok(c.select({ ...request, sourceTick: 5n }));
  const pending = c.offer(other);
  c.withdraw({ ...domain, observation: 'remote' });
  assert.equal(await pending, null);
  assert.equal(c.select(request), null);
  assert.ok(await c.offer({ ...frame, sourceTick: 6n }));
});

test('bounded trusted configuration and ready storage', async () => {
  for (const options of [{ bindings: [] }, { bindings: [binding, binding] },
    { bindings: [binding, remote], maxEntries: 1 }, { maxBytes: 3 },
    { bindings: [{ ...binding, contract: undefined }] }, { bindings: [{ ...binding, canView: true }] }])
    assert.throws(() => publicationCatalogue({ bindings: [binding], ...options }));
  const c = publicationCatalogue({ bindings: [binding, remote], maxBytes: 4 });
  assert.ok(await c.offer(frame));
  assert.ok(await c.offer({ ...frame, sourceTick: 5n }));
  const other = { ...frame, observation: 'remote' };
  assert.equal(await c.offer(other), null);
  c.withdraw(key);
  assert.ok(await c.offer(other));
});
