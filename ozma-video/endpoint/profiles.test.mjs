// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { decoderProfiles } from './profiles.js';
import { encodeOperation } from './operations.js';

// One black 16x16 x264 baseline key picture, Annex B, SEI removed.
const stream = Buffer.from('AAAAAWdCwB/ZHsBEAAADAAQAAAMAyDxgySAAAAABaMuDyyAAAAFliIQK8mKAAKe+', 'base64');
const pixels = Uint8Array.from({length:1024}, (_, i)=>i%4===3 ? 255 : 0);
const dimensions = {width:16, height:16};
const query = {...dimensions, codec:1};
function sample(profile=0, error=0) {
  const bytes = Buffer.alloc(68 + stream.length);
  bytes.write('OVC1'); bytes[4] = 1; bytes[5] = error;
  bytes.writeUInt16BE(profile, 6);
  bytes.writeUInt16BE(16, 24); bytes.writeUInt16BE(16, 26);
  bytes.writeUInt32BE(stream.length, 28);
  bytes.set(createHash('sha256').update(pixels).digest(), 36);
  bytes.set(stream, 68);
  return {...dimensions, bytes};
}
class Reconstruction {
  static live = 0;
  constructor() { Reconstruction.live++; }
  seed(next, data) { this.data = data; }
  pixels() { return this.data; }
  free() { Reconstruction.live--; }
}
const ledger = options=>decoderProfiles({Reconstruction, decode:async()=>pixels, ...options});

test('default WebCodecs path requires actual output matching the sample digest', async t=>{
  const names = ['VideoDecoder','EncodedVideoChunk'];
  for (const name of names) {
    const original = Object.getOwnPropertyDescriptor(globalThis, name);
    t.after(()=>original ? Object.defineProperty(globalThis,name,original) : delete globalThis[name]);
  }
  let wrong = true, closed = 0;
  globalThis.EncodedVideoChunk = class { constructor({data}) { this.data = data; } };
  globalThis.VideoDecoder = class {
    static async isConfigSupported() { return {supported:true}; }
    constructor({output}) { this.output = output; }
    configure({codec}) { assert.equal(codec, 'avc1.42001f'); }
    decode({data}) {
      assert.deepEqual(Buffer.from(data), stream);
      this.output({visibleRect:dimensions, close(){}, copyTo(target) {
        target.set(pixels); if (wrong) target[0]++;
      }});
    }
    async flush() {}
    close() { closed++; }
  };
  const p = decoderProfiles({Reconstruction});
  assert.equal(p.lookup(query), false);
  assert.equal(await p.probe(sample()), false);
  assert.equal(p.lookup(query), false);
  wrong = false;
  assert.equal(await p.probe(sample()), true);
  assert.equal(p.lookup(query), true);
  for (const change of [{codec:2},{width:32},{height:32},{profile:1},{corrected:true},{error:1}])
    assert.equal(p.lookup({...query,...change}), false);
  assert.equal(closed, 2);
  assert.equal(Reconstruction.live, 0);
});

test('rejects operations, truncated samples, excess error and failed revalidation', async ()=>{
  let calls = 0;
  const p = ledger({decode:()=>{ calls++; return pixels; }});
  const seed = encodeOperation({...dimensions, kind:'seed', epoch:1n, next:1n, data:pixels});
  for (const bytes of [seed, sample().bytes.subarray(0,67), sample().bytes.subarray(0,-1), sample(0,2).bytes])
    assert.equal(await p.probe({...dimensions, bytes}), false);
  assert.equal(calls, 0);
  assert.equal(await p.probe(sample()), true);
  const bad = sample(); bad.bytes[36]++;
  const pending = p.probe(bad);
  bad.bytes[36]--;
  assert.equal(p.lookup(query), false);
  assert.equal(await pending, false);
  assert.equal(p.lookup(query), false);
  assert.equal(await ledger({decode:()=>{throw Error();}}).probe(sample()), false);
});

test('bounded insertion order, exact TTL, targeted and global invalidation', async ()=>{
  for (const capacity of [0,1.5,Infinity,1025]) assert.throws(()=>ledger({capacity}));
  assert.throws(()=>ledger({ttlMs:0}));
  let time = 5;
  const p = ledger({capacity:2, ttlMs:10, now:()=>time});
  const canonical = {...query, profile:1}, tolerant = {...query, error:2};
  assert.equal(await p.probe(sample()), true);
  assert.equal(await p.probe(sample(1)), true);
  assert.equal(await p.probe({...sample(0,2), maxError:2}), true);
  assert.equal(p.lookup(query), false);
  assert.equal(p.lookup(canonical), true);
  p.invalidate(canonical);
  assert.equal(p.lookup(canonical), false);
  time = 14;
  assert.equal(p.lookup(tolerant), true);
  time = 15;
  assert.equal(p.lookup(tolerant), false);
  assert.equal(await p.probe(sample()), true);
  p.invalidate();
  assert.equal(p.lookup(query), false);
});

test('pending probe never blocks fallback or repopulates invalidated evidence', async ()=>{
  for (const close of [false,true]) {
    let release, calls = 0;
    const p = ledger({decode:()=>new Promise(resolve=>{calls++; release = resolve;})});
    const pending = p.probe(sample());
    assert.equal(p.lookup(query), false);
    if (close) p.close(); else p.invalidate(query);
    assert.equal(await p.probe(sample()), false);
    assert.equal(calls, 1);
    release(pixels);
    assert.equal(await pending, false);
    assert.equal(p.lookup(query), false);
    p.close(); p.close();
    assert.equal(await p.probe(sample()), false);
    assert.equal(Reconstruction.live, 0);
  }
});
