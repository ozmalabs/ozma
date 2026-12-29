import assert from 'node:assert/strict';
import test from 'node:test';
import { observeResources } from './resources.js';

const input = { codec: 'vp8', width: 640, height: 360, nowMs: 100, ttlMs: 50 };

function browser(t, { VideoEncoder, VideoDecoder, navigator } = {}) {
  for (const [key, value] of Object.entries({ VideoEncoder, VideoDecoder, navigator })) {
    const original = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => {
      if (original) Object.defineProperty(globalThis, key, original);
      else delete globalThis[key];
    });
  }
}

test('missing APIs and measurements produce a JSON-safe snapshot', async t => {
  browser(t);
  const result = await observeResources(input);
  assert.deepEqual(result, { observedMs: 100, expiresMs: 150, encode: false, decode: false,
    gpu: null, memoryGiB: null, encodeMs: null, decodeMs: null, processMs: null });
  assert.deepEqual(JSON.parse(JSON.stringify(result)), result);
});

test('probes the requested realtime configuration independently of WebGPU', async t => {
  let encoder, decoder;
  browser(t, {
    VideoEncoder: { async isConfigSupported(config) { encoder = config; return { supported: true }; } },
    VideoDecoder: { async isConfigSupported(config) { decoder = config; return { supported: false }; } },
    navigator: { deviceMemory: 8, gpu: { async requestAdapter() { return {}; } } },
  });
  const codec = 'avc1.42E01E';
  const result = await observeResources({ ...input, codec });
  assert.deepEqual(encoder, { codec, width: 640, height: 360, bitrate: 2_000_000,
    framerate: 30, latencyMode: 'realtime', avc: { format: 'annexb' } });
  assert.deepEqual(decoder, { codec, codedWidth: 640, codedHeight: 360, optimizeForLatency: true });
  assert.equal(result.encode, true);
  assert.equal(result.decode, false);
  assert.equal(result.gpu, true);
  assert.equal(result.memoryGiB, 8);
  assert.equal(result.encodeMs, null);
});

test('probe failures leave other observations intact', async t => {
  browser(t, {
    VideoEncoder: { async isConfigSupported() { throw Error('blocked'); } },
    VideoDecoder: { async isConfigSupported() { return { supported: true }; } },
    navigator: { get deviceMemory() { throw Error('blocked'); },
      gpu: { async requestAdapter() { throw Error('blocked'); } } },
  });
  const result = await observeResources(input);
  assert.equal(result.encode, false);
  assert.equal(result.decode, true);
  assert.equal(result.gpu, null);
  assert.equal(result.memoryGiB, null);
  assert.equal((await observeResources({ ...input, width: 0 })).decode, false);
});

test('nearest-rank p95 ignores invalid samples, preserves zero and leaves inputs untouched', async t => {
  browser(t, { navigator: { gpu: { async requestAdapter() { return null; } } } });
  const samples = { encodeMs: Object.freeze(Array.from({ length: 20 }, (_, i) => 20 - i)),
    decodeMs: [NaN, Infinity, -1, '5', null, 0], processMs: [0.125, 1.75] };
  const result = await observeResources({ ...input, samples, ttlMs: 0 });
  assert.equal(result.encodeMs, 19);
  assert.equal(result.decodeMs, 0);
  assert.equal(result.processMs, 1.75);
  assert.equal(result.gpu, false);
  assert.equal(result.expiresMs, result.observedMs);
});

test('rejects invalid freshness bounds', async () => {
  for (const bad of [{ ttlMs: -1 }, { nowMs: NaN }, { ttlMs: Infinity },
    { nowMs: Number.MAX_VALUE, ttlMs: Number.MAX_VALUE }]) {
    await assert.rejects(observeResources({ ...input, ...bad }), RangeError);
  }
});
