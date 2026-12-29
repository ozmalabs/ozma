// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { residentCompositor } from './resident.js';

test('resident validates grants, profiles and placement before requesting WebGPU', async () => {
  const canvas = { width: 2, height: 1 };
  const source = { ...canvas, id: 1, canView: () => true,
    profile: { primaries: 'rec709', transfer: 'srgb', whiteNits: 100 } };
  const create = (changes, layer = {}) => residentCompositor({ canvas, sources: [{ ...source, ...changes }],
    layout: [{ id: 1, x: 0, y: 0, ...layer }] });
  await assert.rejects(create({ revision: -1n }), /grant/);
  await assert.rejects(create({ canView: true }), /grant/);
  await assert.rejects(create({ profile: { ...source.profile, transfer: 'pq' } }), /profile/);
  await assert.rejects(create({}, { x: 1 }), /placement/);
  await assert.rejects(create({}, { opacity: NaN }), /placement/);
});

async function exercise(residentCompositor, colourCompositor) {
  const request = GPUAdapter.prototype.requestDevice;
  const write = GPUQueue.prototype.writeTexture, map = GPUBuffer.prototype.mapAsync;
  const uploads = [];
  let maps = 0;
  GPUQueue.prototype.writeTexture = function(...args) {
    uploads.push(args[1].byteLength);
    return write.apply(this, args);
  };
  GPUBuffer.prototype.mapAsync = function(...args) { maps++; return map.apply(this, args); };
  let device;
  GPUAdapter.prototype.requestDevice = async function() {
    device = await request.call(this);
    device.pushErrorScope('validation');
    return device;
  };
  const check = (ok, reason) => { if (!ok) throw Error(reason); };
  const width = 11, height = 5;
  const canvas = new OffscreenCanvas(width, height);
  const copy = new OffscreenCanvas(width, height).getContext('2d');
  const profile = { primaries: 'rec709', transfer: 'srgb', whiteNits: 100 };
  let allowed = true;
  const sources = [
    { id: 'back', width, height, profile, canView: () => true },
    { id: 'front', width: 5, height: 2, revision: 2n, canView: () => allowed,
      profile: { primaries: 'display-p3', transfer: 'linear', unitNits: 75 } },
  ];
  const layout = [{ id: 'back', x: 0, y: 0 },
    { id: 'front', x: 1, y: 1, width: 10, height: 4, opacity: .67 }];
  const cpu = colourCompositor({ sources, nodes: [{ id: 'root', width, height, layout }], root: 'root',
    output: { ...profile, peakNits: 100, toneMap: 'clip' } });
  const gpu = await residentCompositor({ canvas, sources, layout });
  GPUAdapter.prototype.requestDevice = request;
  check(gpu.backend === 'webgpu', 'missing WebGPU');
  function compare(label) {
    copy.clearRect(0, 0, width, height);
    const snapshot = canvas.transferToImageBitmap();
    copy.drawImage(snapshot, 0, 0);
    snapshot.close();
    const actual = copy.getImageData(0, 0, width, height).data;
    const expected = cpu.read();
    for (let i = 0; i < actual.length; i++) {
      const error = Math.abs(actual[i] - expected[i]*255);
      check(error <= 2, `${label} byte ${i}: ${actual[i]} vs ${expected[i]*255}`);
    }
  }
  const tile = (x, y, width, height, pixels) => ({ x, y, width, height, pixels });
  const base = new Uint8Array(width*height*4);
  for (let i = 0; i < base.length; i++) base[i] = i%4 === 3 ? 255 : 40 + i%150;
  const front = new Uint8Array(40);
  for (let i = 0; i < front.length; i++) front[i] = i*29;
  const patch = new Uint8Array(27).subarray(3).fill(211);
  const change = tile(2, 0, 3, 2, patch);
  try {
    check(gpu.push('back', 1n, [tile(0,0,width,height,base)]) && cpu.push('back', 1n, base), 'base');
    check(gpu.push('front', 1n, [tile(0,0,5,2,front)], 2n) && cpu.push('front', 1n, front, 2n), 'overlay');
    const error = await device.popErrorScope();
    if (error) throw Error(error.message);
    compare('linear blend');
    const before = gpu.stats();
    check(!gpu.push('front', 2n, [change, { ...change, x: 3 }], 2n), 'invalid batch');
    check(!gpu.push('front', 1n, [change], 2n) && !gpu.push('front', 2n, [change], 1n), 'stale');
    check(gpu.push('front', 2n, [change], 2n), 'sparse upload');
    front.set(patch.subarray(0,12), 8);
    front.set(patch.subarray(12), 28);
    patch.fill(0);
    check(cpu.push('front', 2n, front, 2n), 'cpu update');
    check(gpu.stats().uploadBytes-before.uploadBytes === 24 && gpu.stats().tiles-before.tiles === 1, 'upload volume');
    check(String(uploads) === '220,40,24' && maps === 0, 'unexpected GPU transfers');
    compare('sparse');
    allowed = false;
    gpu.tick();
    compare('withdrawn');
    allowed = true;
    check(!gpu.push('front', 3n, [change], 2n), 'resurrected');
    const grant = { revision: 3n, canView: () => true };
    check(gpu.renew('front', grant) && cpu.renew('front', grant), 'renew');
    front.fill(0);
    front.set([255,0,0,255]);
    check(gpu.push('front', 1n, [tile(0,0,1,1,front.subarray(0,4))], 3n) &&
      cpu.push('front', 1n, front, 3n), 'fresh grant');
    compare('no old pixels');
    check(gpu.revoke('front') && cpu.revoke('front'), 'revoke');
    compare('revoked');
    check(gpu.revoke('back') && cpu.revoke('back'), 'last revoke');
    compare('transparent');
    const expiry = Date.now() + 100;
    check(gpu.renew('back', { revision: 1n, canView: () => true, expiresAt: expiry }) &&
      gpu.push('back', 1n, [tile(0,0,width,height,base)], 1n), 'expiring grant');
    const presentations = gpu.stats().presentations;
    await new Promise(resolve => setTimeout(resolve, 150));
    check(gpu.stats().presentations === presentations+1, 'expiry without tick');
    compare('expired');
    check(!gpu.stats().closed, 'device error');
    device.destroy();
    await device.lost;
    check(gpu.stats().closed && !canvas.getContext('webgpu').getConfiguration(), 'device loss');
  } finally {
    GPUQueue.prototype.writeTexture = write;
    GPUBuffer.prototype.mapAsync = map;
    gpu.close(); cpu.close();
  }
  check(!gpu.push('front', 4n, [change], 3n), 'closed');
}

test('Chromium resident WebGPU presentation vs CPU colourCompositor', {
  skip: !process.env.OZMA_CHROMIUM && process.env.OZMA_WEBGPU_TEST !== '1',
}, () => {
  const url = name => 'data:text/javascript;base64,' + readFileSync(new URL(name, import.meta.url)).toString('base64');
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
    const { residentCompositor } = await import('${url('./resident.js')}');
    const { colourCompositor } = await import('${url('./colour.js')}');
    await (${exercise})(residentCompositor, colourCompositor);
  }` });
});
