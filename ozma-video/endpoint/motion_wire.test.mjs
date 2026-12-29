// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { motionWireReceiver } from './motion_wire.js';

const config = { width: 33, height: 2, epoch: (1n << 63n) + 3n, revision: 7n, canView: () => true };
const seed = Uint8Array.from({ length: 264 }, (_, i) => i);
function tag(bytes) {
  let hash = 0xcbf29ce484222325n;
  for (const byte of bytes) hash = BigInt.asUintN(64, (hash ^ BigInt(byte)) * 0x100000001b3n);
  const out = Buffer.alloc(8);
  out.writeBigUInt64LE(hash);
  return out;
}
function packet(prior, next, data, sequence = 2n, mode = 0) {
  const header = Buffer.alloc(57);
  header.write('OVT1');
  [config.epoch, config.revision, sequence - 1n, sequence].forEach((v, i) => header.writeBigUInt64BE(v, 4 + i * 8));
  header.writeUInt16BE(33, 36);
  header.writeUInt16BE(2, 38);
  tag(prior).copy(header, 40);
  tag(next).copy(header, 48);
  header[56] = mode;
  return Buffer.concat([header, Buffer.from(data)]);
}
function patch(base, edits) {
  const body = Buffer.concat([Buffer.from('OVD1'), tag(base), Buffer.from(edits)]);
  return [0, body.length + 8, ...body, ...tag(body)];
}

test('OVT1 immutable copies, raw edge, patches, full refresh and sequence recovery', async t => {
  const rx = await motionWireReceiver(config);
  t.after(() => rx.close());
  const shifted = seed.slice().copyWithin(0, 4, 132).copyWithin(132, 136, 264);
  shifted.set(seed.subarray(124, 128), 128);
  shifted.set(seed.subarray(256, 260), 260);
  const first = packet(seed, shifted, [3, 1, 0, 3, 255, 0]);
  await assert.rejects(rx.apply(2n, first));
  await assert.rejects(rx.seed(0n, seed));
  const input = seed.slice();
  const pending = rx.seed(1n, input);
  input.fill(0);
  await assert.rejects(rx.apply(2n, first), /busy/);
  (await pending).fill(0);
  await assert.rejects(rx.seed(1n, seed));
  await assert.rejects(rx.apply(3n, first));
  for (const offset of [0, 4, 19, 27, 35, 37, 39, 40, 48, 56, 57, 58, 59]) {
    const bad = Buffer.from(first);
    bad[offset] ^= 128;
    await assert.rejects(rx.apply(2n, bad));
  }
  await assert.rejects(rx.apply(2n, first.subarray(0, -1)));
  await assert.rejects(rx.apply(2n, Buffer.concat([first, Buffer.of(0)])));
  const result = await rx.apply(2n, first);
  assert.deepEqual(result, shifted);
  result.fill(0);
  await assert.rejects(rx.apply(2n, first));

  const base = shifted.filter((_, i) => i % 132 < 128);
  const next = shifted.slice();
  next[259] += 255;
  next.fill(13, 128, 132);
  next.fill(14, 260);
  const raw = [1, 13, 13, 13, 13, 14, 14, 14, 14];
  const patched = edits => packet(shifted, next, [2, ...patch(base, edits), ...raw], 3n);
  for (const edits of [[0, 0], [128, 0, 1], [128, 32, 1], [128, 2, 1], [128, 1], [255, 1, 255, 0, 1]])
    await assert.rejects(rx.apply(3n, patched(edits)), /packet/);
  const good = patched([255, 1, 255]);
  for (const offset of [60, 64, 75]) {
    const bad = Buffer.from(good);
    bad[offset] ^= 1;
    await assert.rejects(rx.apply(3n, bad), /OVD1/);
  }
  assert.deepEqual(await rx.apply(3n, good), next);
  const moved = next.slice().copyWithin(0, 4, 132).copyWithin(132, 136, 264);
  const source = moved.filter((_, i) => i % 132 < 128);
  moved[0] += 9;
  assert.deepEqual(await rx.apply(4n, packet(next, moved, [4, 1, 0, ...patch(source, [0, 9]), 0], 4n)), moved);
  assert.deepEqual(await rx.apply(5n, packet(moved, seed, seed, 5n, 1)), seed);
  await rx.seed(10n, seed);
  assert.deepEqual(await rx.apply(11n, packet(seed, seed, [0, 0], 11n)), seed);
});

test('grant withdrawal during execution discards output and closes the receiver', async () => {
  let allowed = true;
  const rx = await motionWireReceiver({ ...config, canView: () => allowed });
  await rx.seed(1n, seed);
  const pending = rx.apply(2n, packet(seed, seed, [0, 0]));
  allowed = false;
  await assert.rejects(pending, /grant/);
  allowed = true;
  await assert.rejects(rx.seed(3n, seed), /closed/);
  await assert.rejects(motionWireReceiver({ ...config, canView: undefined }), /grant/);
});

test('Chromium SwiftShader presents verified frames, handles revocation and verifies native capture',
  { skip: process.env.OZMA_WEBGPU_TEST !== '1' }, () => {
    const opaque = seed.map((v, i) => i % 4 === 3 ? 255 : v);
    const shifted = opaque.slice().copyWithin(0, 4, 132).copyWithin(132, 136, 264);
    const edge = shifted.slice();
    edge.set([1,2,3,255], 128);
    edge.set([4,5,6,255], 260);
    const edgeData = [0,1,1,2,3,255,4,5,6,255];
    const report = execFileSync('python3', ['-c', `
import os, sys
from pathlib import Path
from playwright.sync_api import sync_playwright
with sync_playwright() as p:
    browser = p.chromium.launch(executable_path=os.getenv('OZMA_CHROMIUM'),
        args=['--enable-unsafe-webgpu', '--use-angle=swiftshader', '--enable-features=Vulkan',
              '--disable-vulkan-surface', '--use-vulkan=swiftshader'])
    page = browser.new_page()
    page.route('https://localhost/', lambda r: r.fulfill(content_type='text/html', body='ok'))
    page.route('https://localhost/*.js', lambda r: r.fulfill(content_type='text/javascript', path=Path(r.request.url).name))
    page.route('https://localhost/sample', lambda r: r.fulfill(path=os.getenv('OV_MOTION_EXPORT', '/tmp/opencode/ov-motion-receiver3.bin')))
    page.goto('https://localhost/')
    print(page.evaluate(sys.stdin.read()))
    browser.close()
`], { cwd: fileURLToPath(new URL('.', import.meta.url)), timeout: 60000, input: `async () => {
      const { motionWireReceiver } = await import('/motion_wire.js');
      let allowed = true;
      const stream = await motionWireReceiver({ width: 33, height: 2, epoch: ${config.epoch}n,
        revision: 7n, canView: () => allowed });
      const canvas = document.createElement('canvas');
      canvas.width = 33;
      canvas.height = 2;
      const ctx = canvas.getContext('webgpu');
      // Enable texture inspection only in this test.
      const configure = ctx.configure.bind(ctx);
      ctx.configure = options => configure({ ...options,
        usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.COPY_SRC });
      const reject = (p, re) => p.then(() => { throw Error('unexpected success'); },
        e => { if (!re.test(e.message)) throw e; });
      const base = Uint8Array.of(${opaque});
      const shifted = Uint8Array.of(${shifted});
      const packet = Uint8Array.of(${[...packet(opaque, shifted, [3, 1, 0, 0])]});
      const map = GPUBuffer.prototype.mapAsync, write = GPUQueue.prototype.writeBuffer;
      const copy = GPUCommandEncoder.prototype.copyBufferToBuffer;
      let maps = 0, writes = 0, mapped = 0, copied = 0;
      GPUCommandEncoder.prototype.copyBufferToBuffer = function(...args) {
        if (args[2].usage & GPUBufferUsage.MAP_READ) copied += args[4];
        return copy.apply(this, args);
      };
      GPUBuffer.prototype.mapAsync = function(...args) {
        maps++; mapped += args[2] ?? this.size;
        return map.apply(this, args);
      };
      GPUQueue.prototype.writeBuffer = function(...args) { writes++; return write.apply(this, args); };
      try {
        await reject(stream.present(canvas), /verified/);
        if (await stream.seed(1n, base, {copy:false}) !== undefined) throw Error('seed copy');
        await reject(stream.present(new OffscreenCanvas(32, 2)), /dimensions/);
        await stream.present(canvas);
        if (maps || writes !== 1) throw Error('seed transfers');
        const bad = packet.slice();
        bad[48] ^= 1;
        await reject(stream.apply(2n, bad, {copy:false}), /output checksum/);
        await reject(stream.present(canvas), /verified/);
        if (await stream.apply(2n, packet, {copy:false}) !== undefined) throw Error('update copy');
        if (maps !== 2) throw Error('verification readbacks');
        const before = writes;
        const pending = stream.present(canvas);
        // Snapshot in the submit task, before the swap texture expires.
        const {device, format} = ctx.getConfiguration();
        const check = device.createBuffer({size:512, usage:GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST});
        const encoder = device.createCommandEncoder();
        encoder.copyTextureToBuffer({texture:ctx.getCurrentTexture()}, {buffer:check, bytesPerRow:256}, [33,2]);
        device.queue.submit([encoder.finish()]);
        await reject(stream.present(canvas), /busy/);
        await pending;
        await map.call(check, GPUMapMode.READ);
        const pixels = new Uint8Array(check.getMappedRange());
        for (let i = 0; i < shifted.length; i++) {
          const channel = format === 'bgra8unorm' && !(i & 1) ? i ^ 2 : i;
          if (pixels[channel + (i < 132 ? 0 : 124)] !== shifted[i]) throw Error('canvas pixel byte ' + i);
        }
        check.destroy();
        if (maps !== 2 || writes !== before) throw Error('presentation transfers');
        await stream.apply(3n, Uint8Array.of(${[...packet(shifted, shifted, [0, 0], 3n)]}), {copy:false});
        if (maps !== 2 || writes !== before) throw Error('unchanged frame transfers');
        if (mapped !== 512 || copied !== mapped) throw Error('two 32x2 readbacks');
        const edgePacket = Uint8Array.of(${[...packet(shifted, edge, edgeData, 4n)]});
        const changed = await stream.apply(4n, edgePacket);
        if (String(changed) !== '${edge}' || maps !== 3 || mapped !== 520 || copied !== mapped)
          throw Error('1x2 edge readback');
        await stream.apply(5n, Uint8Array.of(${[...packet(edge, edge, [3,0,0,3,0,0], 5n)]}));
        if (maps !== 4 || mapped !== 784 || copied !== mapped) throw Error('dense readback');
        const revoked = stream.present(canvas);
        allowed = false;
        await reject(revoked, /grant/);
        if (ctx.getConfiguration()) throw Error('canvas still configured');
        await reject(stream.present(canvas), /closed/);
      } finally {
        stream.close();
        GPUQueue.prototype.writeBuffer = write;
      }
      const rx = await motionWireReceiver({ width: 64, height: 64, epoch: 1n, revision: 1n, canView: () => true });
      const data = await (await fetch('/sample')).arrayBuffer(), view = new DataView(data);
      let count = 0, deltas = 0;
      maps = mapped = copied = 0;
      try {
        for (let offset = 0; offset < data.byteLength;) {
          const size = view.getUint32(offset), digest = new Uint8Array(data, offset + 4, 32);
          const mode = view.getUint8(offset + 36), bytes = new Uint8Array(data, offset + 37, size - 1);
          offset += 36 + size;
          const seq = BigInt(++count);
          if (mode === 1) {
            if (++deltas === 1) {
              const bad = bytes.slice();
              bad[48] ^= 1;
              await rx.apply(seq, bad).then(() => { throw Error('accepted corrupt frame'); }, e => {
                if (!/output checksum/.test(e.message)) throw e;
              });
              maps = mapped = copied = 0;
            }
          } else if (mode !== 0) throw Error('unknown mode');
          const pixels = await (mode ? rx.apply(seq, bytes) : rx.seed(seq, bytes));
          const actual = new Uint8Array(await crypto.subtle.digest('SHA-256', pixels));
          if (rx.backend !== 'webgpu' || !actual.every((v, i) => v === digest[i])) throw Error('frame ' + count);
        }
        if (count !== 33 || !deltas) throw Error('incomplete capture');
        if (copied !== mapped || mapped > maps * 16384) throw Error('capture transfers');
        return { maps, mapped, copied, fullReadbacks: maps * 16384 };
      } finally {
        rx.close();
        GPUBuffer.prototype.mapAsync = map;
        GPUCommandEncoder.prototype.copyBufferToBuffer = copy;
      }
    }` });
    console.log('Native capture verification bytes:', report.toString().trim());
  });
