// SPDX-License-Identifier: AGPL-3.0-only

import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createProcessor, createResidentProcessor } from './gpu.js';

// Shared by Node and the optional browser test. Include odd row pitches,
// nonzero view offsets, transparent pixels, overlap and buffer reuse.
async function exercise(createProcessor, backend) {
  const width = 17, height = 9;
  const processor = await createProcessor({ width, height });
  let base = new Uint8Array(width * height * 4 + 1).subarray(1).fill(37);
  const expected = new Uint8Array(base);
  try {
    for (const [x, y, w, h] of [[2, 1, 5, 7], [4, 3, 13, 6], [0, 0, 17, 9], [16, 8, 1, 1]]) {
      const data = new Uint8Array(w * h * 4 + 3).subarray(3);
      for (let i = 0; i < data.length; i++) data[i] = i % 4 === 3 ? 0 : i + x + 1;
      const before = new Uint8Array(base);
      const pending = processor.replace(base, { x, y, width: w, height: h, data });
      for (let i = 0; i < w * h; i++) {
        const dest = (y + Math.floor(i / w)) * width + x + i % w;
        expected.set(data.subarray(i * 4, i * 4 + 4), dest * 4);
      }
      if (base.some((v, i) => v !== before[i])) throw Error('base mutated');
      base.fill(99);
      data.fill(82);
      base = await pending;
      if (processor.backend !== backend) throw Error(`unexpected backend ${processor.backend}`);
      if (!(base instanceof Uint8Array) || base.length !== expected.length ||
          base.some((v, i) => v !== expected[i])) throw Error('incorrect replacement');
    }
  } finally { processor.close(); }
}

async function exerciseResident(create, backend) {
  const width = 17, height = 9;
  const p = await create({ width, height });
  const expected = new Uint8Array(width * height * 4).fill(37);
  async function check() {
    const result = await p.read();
    if (p.backend !== backend || !(result instanceof Uint8Array) ||
        result.length !== expected.length || result.some((v, i) => v !== expected[i]))
      throw Error(`incorrect resident frame (${p.backend})`);
    result.fill(0);
  }
  try {
    const base = new Uint8Array(expected.length + 1).subarray(1).fill(37);
    const seed = p.seed(base);
    base.fill(99);
    await seed;
    for (const [x, y, w, h] of [[2, 1, 5, 7], [4, 3, 13, 6], [16, 8, 1, 1], [0, 1, 17, 1]]) {
      const data = new Uint8Array(w * h * 4 + 3).subarray(3);
      for (let i = 0; i < data.length; i++) {
        const pixel = Math.floor(i / 4);
        const dest = (y + Math.floor(pixel / w)) * width + x + pixel % w;
        expected[dest * 4 + i % 4] = data[i] = i % 4 === 3 ? 0 : i + x + 1;
      }
      const patch = p.replace({ x, y, width: w, height: h, data });
      data.fill(82);
      await patch;
    }
    await check();
    await check();
    await p.seed(expected.fill(71));
    await check();
  } finally { p.close(); }
}

function mockGPU(t, gpu) {
  const original = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { gpu } });
  t.after(() => {
    if (original) Object.defineProperty(globalThis, 'navigator', original);
    else delete globalThis.navigator;
  });
}

test('exact CPU composition without WebGPU or after adapter rejection', async t => {
  const gpu = { requestAdapter: async () => null };
  mockGPU(t, gpu);
  await exercise(createProcessor, 'cpu');
  await exerciseResident(createResidentProcessor, 'cpu');
  gpu.requestAdapter = async () => { throw Error('denied'); };
  await exercise(createProcessor, 'cpu');
  await exerciseResident(createResidentProcessor, 'cpu');
});

test('resident validation preserves state; seed required and close is final', async t => {
  mockGPU(t, null);
  await assert.rejects(createResidentProcessor({ width: 4096, height: 4097 }), RangeError);
  const p = await createResidentProcessor({ width: 2, height: 2 });
  const base = new Uint8Array(16).fill(1);
  const patch = { x: 1, y: 1, width: 1, height: 1, data: new Uint8Array(4) };
  await assert.rejects(p.read(), /seed/);
  await assert.rejects(p.replace(patch), /seed/);
  await p.seed(base);
  await assert.rejects(p.seed(new Uint32Array(4)), TypeError);
  await assert.rejects(p.replace({ ...patch, data: base }), TypeError);
  await assert.rejects(p.replace({ ...patch, x: 2 }), RangeError);
  assert.deepEqual(await p.read(), base);
  p.close();
  p.close();
  await assert.rejects(p.seed(base), /closed/);
  await assert.rejects(p.replace(patch), /closed/);
  await assert.rejects(p.read(), /closed/);
});

test('rejects invalid sizes, regions, formats and use after close', async () => {
  for (const [width, height] of [[8193, 1], [4096, 4097], [1.5, 1], [1, 0]])
    await assert.rejects(createProcessor({ width, height }), RangeError);
  const p = await createProcessor({ width: 2, height: 2 });
  const base = new Uint8Array(16);
  const region = { x: 1, y: 1, width: 1, height: 1, data: base.subarray(0, 4) };
  for (const invalid of [{ x: -1 }, { y: 0.5 }, { width: 2 }, { height: 0 }, { height: 2 }])
    await assert.rejects(p.replace(base, { ...region, ...invalid }), RangeError);
  await assert.rejects(p.replace(base.subarray(1), region), TypeError);
  for (const data of [base, new Uint32Array(1), null])
    await assert.rejects(p.replace(base, { ...region, data }), TypeError);
  p.close();
  p.close();
  await assert.rejects(p.replace(base, region), /closed/);
});

test('submission error releases both buffers and retries from snapshots', async t => {
  let buffers = 0, destroyed = 0;
  const device = {
    lost: new Promise(() => {}),
    pushErrorScope() {}, popErrorScope() { return null; },
    createBuffer() { buffers++; return { destroy() { buffers--; } }; },
    queue: { writeBuffer() {}, submit() { throw Error('lost'); } },
    createCommandEncoder() { return { copyBufferToBuffer() {}, finish() {} }; },
    destroy() { destroyed++; },
  };
  mockGPU(t, { requestAdapter: async () => ({ requestDevice: async () => device }) });
  if (!globalThis.GPUBufferUsage) {
    globalThis.GPUBufferUsage = { COPY_SRC: 4, COPY_DST: 8, MAP_READ: 1 };
    t.after(() => { delete globalThis.GPUBufferUsage; });
  }
  await exercise(async options => {
    const p = await createProcessor(options);
    assert.equal(p.backend, 'webgpu');
    assert.equal(buffers, 2);
    return p;
  }, 'cpu');
  assert.equal(buffers, 0);
  assert.equal(destroyed, 1);
});

test('resident patches never map; loss or write errors invalidate the frame', async t => {
  if (!globalThis.GPUBufferUsage) {
    globalThis.GPUBufferUsage = { COPY_SRC: 4, COPY_DST: 8, MAP_READ: 1 };
    t.after(() => { delete globalThis.GPUBufferUsage; });
  }
  let device;
  mockGPU(t, { requestAdapter: async () => ({ requestDevice: async () => device }) });
  for (const mode of ['loss', 'error', 'close']) {
    let lose, error, maps = 0, buffers = 0, writes = 0;
    device = {
      lost: new Promise(resolve => { lose = resolve; }),
      pushErrorScope() {}, popErrorScope() { return error; },
      createBuffer() {
        buffers++;
        return { destroy() { buffers--; }, mapAsync() { maps++; } };
      },
      queue: { writeBuffer() { writes++; } }, destroy() {},
    };
    const p = await createResidentProcessor({ width: 2, height: 2 });
    const base = new Uint8Array(16);
    const patch = { x: 1, y: 0, width: 1, height: 2, data: base.subarray(8) };
    await p.seed(base);
    await p.replace(patch);
    assert.equal(writes, 3);
    if (mode === 'error') error = Error('validation');
    const pending = p.replace(patch);
    const concurrent = assert.rejects(p.read(), /busy/);
    if (mode === 'loss') lose();
    if (mode === 'close') p.close();
    const reason = mode === 'close' ? /closed/ : /lost/;
    await assert.rejects(pending, reason);
    await concurrent;
    await assert.rejects(p.read(), reason);
    await assert.rejects(p.seed(base), reason);
    assert.equal(maps, 0);
    assert.equal(buffers, 0);
    p.close();
  }
});

// OZMA_WEBGPU_TEST=1 node --test gpu.test.mjs (optional OZMA_CHROMIUM path).
test('Chromium WebGPU byte parity', { skip: process.env.OZMA_WEBGPU_TEST !== '1' }, () => {
  const source = readFileSync(new URL('./gpu.js', import.meta.url), 'utf8');
  execFileSync('python3', ['-c', `
import os, sys
from playwright.sync_api import sync_playwright
with sync_playwright() as p:
    browser = p.chromium.launch(executable_path=os.getenv('OZMA_CHROMIUM'),
        args=['--enable-unsafe-webgpu', '--use-angle=swiftshader'])
    page = browser.new_page()
    page.route('https://localhost/', lambda r: r.fulfill(content_type='text/html', body='ok'))
    page.goto('https://localhost/')
    page.evaluate(sys.stdin.read())
    browser.close()
`], { timeout: 30000, input: `async () => {
    const { createProcessor, createResidentProcessor } = await import('data:text/javascript;base64,${Buffer.from(source).toString('base64')}');
    await (${exercise})(createProcessor, 'webgpu');
    await (${exerciseResident})(createResidentProcessor, 'webgpu');
    const p = await createProcessor({ width: 1, height: 1 });
    const replace = v => p.replace(new Uint8Array(4), {
      x: 0, y: 0, width: 1, height: 1, data: new Uint8Array(4).fill(v)
    });
    const [a, b] = await Promise.all([replace(1), replace(2)]);
    if (a.some(v => v !== 1) || b.some(v => v !== 2) || p.backend !== 'webgpu')
      throw Error('concurrent replacement');
    const pending = replace(3);
    p.close();
    await pending.then(() => { throw Error('unexpected completion'); }, error => {
      if (!/closed/.test(error.message)) throw error;
    });
  }` });
});
