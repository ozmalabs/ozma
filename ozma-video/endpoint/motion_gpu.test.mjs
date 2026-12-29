// SPDX-License-Identifier: AGPL-3.0-only

import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createMotionProcessor } from './motion_gpu.js';

async function exercise(create, backend) {
  const width = 23, height = 13;
  const p = await create({ width, height });
  function bytes(n, seed) {
    const view = new Uint8Array(n + 3).subarray(3);
    for (let i = 0; i < n; i++) view[i] = i * 73 + seed;
    return view;
  }
  try {
    for (const batch of [[[22, 12, 1, 1, -22, -12, 255]],
      [[0, 0, 11, 13, 12, 0], [12, 0, 11, 13, -12, 0],
       [1, 2, 17, 9, 5, -2, 128], [9, 0, 14, 10, -9, 3, 19]],
      [[0, 0, 23, 13, 0, 0, 255]], [[1, 1, 22, 12, -1, -1]], []]) {
      const base = bytes(width * height * 4, 255);
      const original = base.slice(), expected = base.slice();
      const moves = batch.map(([x, y, w, h, dx, dy, seed]) => {
        const correction = seed && bytes(w * h * 4, seed);
        for (let i = 0; i < w * h * 4; i++) {
          const row = Math.floor(i / (4 * w));
          const dst = ((y + row) * width + x) * 4 + i % (4 * w);
          expected[dst] = original[dst + (dy * width + dx) * 4] + (correction?.[i] ?? 0);
        }
        return { x, y, width: w, height: h, dx, dy, correction };
      });
      const pending = p.apply(base, moves);
      if (base.some((v, i) => v !== original[i])) throw Error('prior mutated');
      base.fill(0);
      for (const m of moves) { m.correction?.fill(0); m.dx = 0; }
      moves.length = 0;
      const actual = await pending;
      if (p.backend !== backend) throw Error(`unexpected backend ${p.backend}`);
      if (!(actual instanceof Uint8Array) || actual.length !== expected.length ||
          actual.some((v, i) => v !== expected[i])) throw Error(`bad motion ${batch}`);
    }
  } finally { p.close(); }
}

async function temporal(create, backend) {
  const p = await create({ width: 3, height: 1 });
  const base = Uint8Array.from({ length: 12 }, (_, i) => i + 1);
  const original = base.slice();
  const move = { x: 0, y: 0, width: 2, height: 1, dx: 1, dy: 0 };
  const correction = Uint8Array.of(255, 254, 253, 252);
  const reject = (promise, pattern) => promise.then(() => { throw Error(`expected ${pattern}`); },
    e => { if (!pattern.test(e.message)) throw e; });
  async function check(ref, bytes) {
    const frame = await p.readback(ref);
    if (p.backend !== backend || frame.length !== bytes.length || frame.some((v, i) => v !== bytes[i]))
      throw Error(`unexpected ${p.backend} frame: ${frame}`);
    frame.fill(0);
  }
  try {
    await reject(p.update([]), /seed/);
    await reject(p.readback(), /reference/);
    const seed = p.seed(base);
    base.fill(0);
    const first = await seed;
    const pending = p.update([move, { ...move, x: 1, width: 1, dx: -1, correction }]);
    correction.fill(0);
    await reject(p.readback(), /busy/);
    const second = await pending;
    const third = await p.update([move]);
    await reject(p.readback(third, { ref: first, pixels: original }), /predecessor/);
    await reject(p.readback(second, { ref: third, pixels: original }), /predecessor/);
    await reject(p.readback(third, { ref: second, pixels: original.subarray(4) }), /packed/);
    const shadow = Uint8Array.of(5,6,7,8, 0,0,0,0, 9,10,11,12);
    const sparse = p.readback(third, { ref: second, pixels: shadow });
    shadow.fill(42);
    if (String(await sparse) !== '0,0,0,0,9,10,11,12,9,10,11,12') throw Error('sparse readback');
    await reject(p.readback(first), /reference/);
    await reject(p.present(null, first), /reference/);
    if (backend === 'cpu') await reject(p.present(null), /unavailable/);
    await reject(p.update([{ ...move, dx: 2 }]), /region/);
    await p.apply(original, [move]);
    await check(second, [5,6,7,8, 0,0,0,0, 9,10,11,12]);
    const expected = [0,0,0,0, 9,10,11,12, 9,10,11,12];
    await check(undefined, expected);
    await p.update([]);
    await check(third, expected);
    await check(undefined, expected);
    await p.seed(original);
    await reject(p.readback(third), /reference/);
    await check(undefined, original);
    const interrupted = p.update([move]);
    p.close();
    await reject(interrupted, /closed/);
  } finally { p.close(); }
  for (const op of [p.seed(base), p.update([]), p.readback(), p.present(null)]) await reject(op, /closed/);
}

test('CPU parity after adapter rejection', async t => {
  const old = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  Object.defineProperty(globalThis, 'navigator', { configurable: true,
    value: { gpu: { async requestAdapter() { throw Error('denied'); } } } });
  t.after(() => {
    if (old) Object.defineProperty(globalThis, 'navigator', old);
    else delete globalThis.navigator;
  });
  await exercise(createMotionProcessor, 'cpu');
  await temporal(createMotionProcessor, 'cpu');
});

test('bounds, packed formats, recovery after rejection and close', async () => {
  for (const [width, height] of [[8193, 1], [4096, 4097], [0, 1], [1, 2.5]])
    await assert.rejects(createMotionProcessor({ width, height }), RangeError);
  const p = await createMotionProcessor({ width: 2, height: 2 });
  const base = new Uint8Array(16).fill(255);
  const move = { x: 1, y: 1, width: 1, height: 1, dx: -1, dy: -1 };
  for (const bad of [{ dx: -2 }, { dy: 1 }, { x: -1 }, { y: 2 }, { width: 0 },
                     { height: 2 }, { dx: 0.1 }, { dy: NaN }])
    await assert.rejects(p.apply(base, [move, { ...move, ...bad }]), RangeError);
  await assert.rejects(p.apply(base, Array(4097).fill(move)), RangeError);
  await assert.rejects(p.apply(base, null), TypeError);
  await assert.rejects(p.apply(base.subarray(1), []), TypeError);
  for (const correction of [null, base, new Uint32Array(1)])
    await assert.rejects(p.apply(base, [{ ...move, correction }]), TypeError);
  const out = await p.apply(base, [{ ...move, correction: Uint8Array.of(1, 2, 0, 255) }]);
  assert.deepEqual(out.slice(12), Uint8Array.of(0, 1, 255, 254));
  p.close();
  p.close();
  await assert.rejects(p.apply(base, []), /closed/);
});

test('Chromium SwiftShader motion parity, concurrency, fallback and close',
  { skip: process.env.OZMA_WEBGPU_TEST !== '1' }, () => {
    const source = readFileSync(new URL('./motion_gpu.js', import.meta.url));
    execFileSync('python3', ['-c', `
import os, sys
from playwright.sync_api import sync_playwright
with sync_playwright() as p:
    browser = p.chromium.launch(executable_path=os.getenv('OZMA_CHROMIUM'),
        args=['--enable-unsafe-webgpu', '--use-angle=swiftshader', '--enable-features=Vulkan',
              '--disable-vulkan-surface', '--use-vulkan=swiftshader'])
    page = browser.new_page()
    page.route('https://localhost/', lambda r: r.fulfill(content_type='text/html', body='ok'))
    page.goto('https://localhost/')
    page.evaluate(sys.stdin.read())
    browser.close()
`], { timeout: 30000, input: `async () => {
      const { createMotionProcessor: create } = await import('data:text/javascript;base64,${source.toString('base64')}');
      await (${exercise})(create, 'webgpu');
      const write = GPUQueue.prototype.writeBuffer, map = GPUBuffer.prototype.mapAsync;
      let uploads = 0, mapped = [];
      GPUQueue.prototype.writeBuffer = function(buffer, offset, bytes, ...rest) {
        if (bytes.byteLength === 12) uploads++;
        return write.call(this, buffer, offset, bytes, ...rest);
      };
      GPUBuffer.prototype.mapAsync = function(...args) { mapped.push(args[2] ?? this.size); return map.apply(this, args); };
      try { await (${temporal})(create, 'webgpu'); }
      finally { GPUQueue.prototype.writeBuffer = write; GPUBuffer.prototype.mapAsync = map; }
      if (uploads !== 2 || String(mapped) !== '8,12,12,12,12,12') throw Error('unexpected frame transfers ' + [uploads, mapped]);
      const large = await create({width: 1920, height: 1080});
      const base = new Uint8Array(1920 * 1080 * 4);
      const tile = {x: 128, y: 64, width: 32, height: 32, dx: 1, dy: -1};
      base[(63 * 1920 + 129) * 4] = 123;
      const copied = [], copy = GPUCommandEncoder.prototype.copyBufferToBuffer;
      GPUBuffer.prototype.mapAsync = function(...args) { mapped.push(args[2] ?? this.size); return map.apply(this, args); };
      GPUCommandEncoder.prototype.copyBufferToBuffer = function(...args) {
        if (args[2].usage & GPUBufferUsage.MAP_READ) copied.push(args[4]);
        return copy.apply(this, args);
      };
      try {
        const seed = await large.seed(base);
        const next = await large.update([tile]);
        const pixels = await large.readback(next, {ref: seed, pixels: base});
        if (pixels[(64 * 1920 + 128) * 4] !== 123 || mapped.at(-1) !== 4096 ||
            copied.length !== 32 || copied.some(n => n !== 128))
          throw Error('1080p tile transfer');
        copied.length = 0;
        const tall = await large.update([{...tile, y: 0, height: 1080, width: 1, dy: 0}]);
        await large.readback(tall, {ref: next, pixels});
        if (copied.length !== 1 || copied[0] !== base.length || mapped.at(-1) !== base.length)
          throw Error('fragmented fallback');
      } finally {
        large.close();
        GPUBuffer.prototype.mapAsync = map;
        GPUCommandEncoder.prototype.copyBufferToBuffer = copy;
      }
      const request = GPUAdapter.prototype.requestDevice;
      let device;
      GPUAdapter.prototype.requestDevice = async function(...args) {
        return device = await request.apply(this, args);
      };
      const chain = await create({ width: 1, height: 1 });
      GPUAdapter.prototype.requestDevice = request;
      const ref = await chain.seed(new Uint8Array(4));
      const canvas = new OffscreenCanvas(1, 1);
      await chain.present(canvas, ref);
      device.destroy();
      await device.lost;
      if (canvas.getContext('webgpu').getConfiguration()) throw Error('canvas still configured');
      if (chain.backend !== 'cpu') throw Error('loss not observed');
      await chain.readback(ref).then(() => { throw Error('stale frame'); }, () => {});
      await chain.update([]).then(() => { throw Error('missing seed'); }, () => {});
      await chain.seed(new Uint8Array(4).fill(7));
      if ((await chain.readback())[0] !== 7) throw Error('reseed failed');
      chain.close();
      const p = await create({ width: 1, height: 1 });
      const apply = v => p.apply(new Uint8Array(4).fill(v), [
        { x: 0, y: 0, width: 1, height: 1, dx: 0, dy: 0 }
      ]);
      const [a, b] = await Promise.all([apply(1), apply(2)]);
      if (a.some(v => v !== 1) || b.some(v => v !== 2) || p.backend !== 'webgpu')
        throw Error('concurrent motion');
      const pending = apply(3);
      p.close();
      await pending.then(() => { throw Error('unexpected completion'); }, e => {
        if (!/closed/.test(e.message)) throw e;
      });
      const submit = GPUQueue.prototype.submit;
      let failed = false;
      GPUQueue.prototype.submit = function() { failed = true; throw Error('submission failed'); };
      try { await (${exercise})(create, 'cpu'); }
      finally { GPUQueue.prototype.submit = submit; }
      if (!failed) throw Error('submission failure not exercised');
    }` });
  });
