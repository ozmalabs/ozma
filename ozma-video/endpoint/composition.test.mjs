// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { compositor } from './composition.js';

// Each nonzero pixel is opaque. Capture actual pixels, not just draw calls.
function canvas(width, height) {
  const pixels = new Map();
  const context = {
    clearRect() { pixels.clear(); },
    drawImage(source, x, y, w = source.width, h = source.height) {
      for (let j = 0; j < h; j++) for (let i = 0; i < w; i++) {
        const value = source.pixel(Math.floor(i * source.width / w), Math.floor(j * source.height / h));
        if (value) pixels.set(`${x+i},${y+j}`, value);
      }
    }
  };
  return { width, height, getContext: () => context, ownerDocument: { createElement: () => canvas(0, 0) },
    pixel: (x, y = 0) => pixels.get(`${x},${y}`) ?? 0 };
}

const tile = (id, x = 0) => ({ id, x, y: 0, width: 2, height: 1, canView: () => true });
const frame = value => ({ width: 1, height: 1, pixel: () => value });
const row = c => [0, 1, 2].map(x => c.pixel(x));

test('borrowed snapshots, layout order, transparent replacement, revoke and close', () => {
  const c = canvas(3, 1);
  const mix = compositor({ canvas: c, layout: [tile('a'), tile('b', 1)] });
  const top = frame(2);
  assert.equal(mix.push('b', 0n, top), true);
  top.pixel = () => assert.fail('borrowed frame used after return');
  assert.equal(mix.push('a', 10n, frame(1)), true);
  assert.deepEqual(row(c), [1, 2, 2]);
  mix.push('b', 1n, frame(0));
  assert.deepEqual(row(c), [1, 1, 0]);
  mix.push('b', 2n, frame(3));
  mix.revoke('b');
  assert.equal(mix.push('b', 3n, frame(4)), false);
  assert.deepEqual(row(c), [1, 1, 0]);
  mix.close(); mix.close();
  assert.equal(mix.push('a', 11n, frame(5)), false);
  assert.deepEqual(row(c), [0, 0, 0]);
});

test('denial and exceptions discard only the affected publication, including on idle tick', () => {
  const c = canvas(3, 1);
  let allowed = true, throwing = false;
  const mix = compositor({ canvas: c, layout: [
    { ...tile(0), canView: () => allowed },
    { ...tile(1, 1), canView() { if (throwing) throw Error(); return true; } }
  ] });
  mix.push(0, 1n, frame(1));
  allowed = false;
  assert.equal(mix.push(1, 1n, frame(2)), true);
  assert.deepEqual(row(c), [0, 2, 2]);
  allowed = true;
  assert.equal(mix.push(0, 2n, frame(1)), false);
  throwing = true;
  mix.tick();
  assert.deepEqual(row(c), [0, 0, 0]);
  mix.close();
});

test('idle expiry repaints overlap and cancels timers on close', t => {
  let now = 100;
  t.mock.method(Date, 'now', () => now);
  const timers = new Map();
  t.mock.method(globalThis, 'setTimeout', (fn, ms) => { timers.set(fn, ms); return fn; });
  t.mock.method(globalThis, 'clearTimeout', fn => timers.delete(fn));
  const c = canvas(3, 1);
  const mix = compositor({ canvas: c, layout: [
    { ...tile('a'), expiresAt: 200 }, { ...tile('b', 1), expiresAt: 110 }
  ] });
  mix.push('a', 1n, frame(1)); mix.push('b', 1n, frame(2));
  assert.deepEqual([...timers.values()], [10]);
  now = 110;
  timers.keys().next().value();
  assert.deepEqual(row(c), [1, 1, 0]);
  assert.equal(mix.push('b', 2n, frame(2)), false);
  assert.deepEqual([...timers.values()], [90]);
  mix.close();
  assert.equal(timers.size, 0);
});

test('sequence and revision fences reject stale work without reading its source', () => {
  const c = canvas(3, 1);
  const mix = compositor({ canvas: c, layout: [tile('a')] });
  const seq = 2n ** 60n;
  assert.equal(mix.push('a', seq, frame(1)), true);
  for (const bad of [seq, seq - 1n, -1n, 2n ** 64n, 5]) assert.equal(mix.push('a', bad), false);
  assert.equal(mix.push('unknown', 1n), false);
  assert.deepEqual(row(c), [1, 1, 0]);
  const grant = { revision: 2n, canView: () => true };
  assert.equal(mix.renew('a', grant), true);
  assert.deepEqual(row(c), [0, 0, 0]);
  assert.equal(mix.push('a', 0n, frame(2), 2n), true);
  assert.equal(mix.renew('a', grant), false);
  assert.equal(mix.renew('a', { ...grant, revision: 1n }), false);
  assert.equal(mix.push('a', seq + 1n), false);
  assert.equal(mix.push('a', seq + 1n, null, 3n), false);
  assert.deepEqual(row(c), [2, 2, 0]);
  mix.close();
});

test('reject invalid or unbounded layouts before snapshot allocation', () => {
  const c = canvas(4096, 4096);
  const a = tile('a');
  for (const layout of [[], [a, a], [tile('')], [tile('a', -1)], [tile('a', 4095)],
    [{ ...a, width: 0 }], [{ ...a, y: 0.5 }], [{ ...a, canView: undefined }],
    [{ ...a, expiresAt: NaN }], Array.from({ length: 33 }, (_, i) => tile(i)),
    [{ ...a, width: 4096, height: 4096 }, tile('b')]]) {
    assert.throws(() => compositor({ canvas: c, layout }));
  }
});
