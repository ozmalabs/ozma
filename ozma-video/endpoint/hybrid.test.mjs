// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { hybridReceiver } from './hybrid.js';
import { encodeOperation } from './operations.js';

const epoch = (1n << 63n) + 3n;
// Same OVD1 fixture as ozma-video-wasm/src/reconstruct.rs.
const raw = Uint8Array.of(255,0,12,255), corrected = Uint8Array.of(1,0,11,255);
const delta = Uint8Array.of(79,86,68,49,119,193,191,145,100,219,82,105,0,2,1,255,97,56,16,195,192,182,98,8);
const stream = Uint8Array.of(0,0,1,5);
function wire({codec=1, error=0, generation=epoch, sequence=1n, correction=new Uint8Array(),
  pixels=correction.length ? corrected : raw} = {}) {
  const b = Buffer.alloc(68 + stream.length + correction.length);
  b.write('OVC1'); b[4] = codec; b[5] = error;
  b.writeBigUInt64BE(generation,8); b.writeBigUInt64BE(sequence,16);
  b.writeUInt16BE(1,24); b.writeUInt16BE(1,26);
  b.writeUInt32BE(stream.length,28); b.writeUInt32BE(correction.length,32);
  b.set(createHash('sha256').update(pixels).digest(),36);
  b.set(stream,68); b.set(correction,68 + stream.length);
  return b;
}
const operation = changes => encodeOperation({kind:'seed', epoch, next:1n, width:1, height:1,
  data:raw, ...changes});

function setup(options={}) {
  const log = {frames:[], refresh:0, calls:[], live:0};
  class Reconstruction {
    constructor() { log.live++; }
    seed(next,data) { this.seq = next; this.data = data.slice(); }
    residual(base,next,x,y,w,h,data) {
      assert.deepEqual([base,next,x,y,w,h],[this.seq,this.seq+1n,0,0,1,1]);
      if (data.length) {
        assert.deepEqual(data,delta);
        assert.deepEqual(this.data,raw);
        this.data = corrected.slice();
      }
      this.seq = next;
    }
    pixels() { return this.data.slice(); }
    free() { log.live--; }
  }
  return {log, ...hybridReceiver({Reconstruction,width:1,height:1,canView:()=>true,
    onFrame:f=>log.frames.push(f),onRefresh:()=>log.refresh++,
    decode:async args=>{ log.calls.push(args); return raw; }, ...options})};
}

test('corrected reference continues synchronously through OVO1; replay is ignored', async () => {
  const {receive,close,log} = setup();
  const b = wire({correction:delta});
  const pending = receive(Buffer.concat([Buffer.alloc(3),b]).subarray(3));
  assert.equal(await receive(operation()),false);
  assert.equal(await pending,true);
  assert.deepEqual(log.frames,[{epoch,sequence:1n,pixels:corrected}]);
  const edit = receive(operation({kind:'residual',base:1n,next:2n,data:new Uint8Array()}));
  assert.deepEqual(log.frames[1],{epoch,sequence:2n,pixels:corrected});
  assert.equal(await edit,true);
  assert.equal(await receive(wire({sequence:2n})),false);
  assert.equal(log.calls.length,1);
  assert.equal(await receive(wire({generation:epoch+1n,sequence:0n})),true);
  assert.equal(await receive(operation({next:9n})),false);
  assert.equal(log.refresh,0);
  close(); close();
  assert.equal(log.live,0);
});

test('codec ids and tolerance are checked before decode', async () => {
  for (const maxError of [-1,0.5,256]) assert.throws(()=>setup({maxError}));
  for (const tolerance of [0,3]) {
    const {receive,log,close} = setup(tolerance ? {maxError:tolerance} : {});
    assert.equal(await receive(wire({error:tolerance+1})),false);
    for (const codec of [1,2,3]) {
      assert.equal(await receive(wire({codec,error:tolerance,sequence:BigInt(codec)})),true);
      assert.deepEqual(log.calls[codec-1],{codec,width:1,height:1,data:stream});
    }
    assert.equal(log.calls.length,3);
    close();
  }
});

test('malformed framing, sidecars and decoder failures request refresh', async () => {
  const {receive,log} = setup();
  const bad = [null,wire().subarray(0,4),wire().subarray(0,-1),wire({codec:0}),
    wire({correction:delta.slice(0,21)}),wire({correction:new Uint8Array(22)})];
  for (const i of [4,6,24,26,28,32]) {
    const b = wire(); b[i] = 255; bad.push(b);
  }
  for (const b of bad) assert.equal(await receive(b),false);
  assert.equal(log.calls.length,0);
  assert.equal(log.refresh,bad.length);
  for (const decode of [async()=>[1],async()=>raw.slice(1),async()=>{throw Error();}]) {
    const r = setup({decode});
    assert.equal(await r.receive(wire()),false);
    assert.equal(r.log.refresh,1);
    assert.equal(r.log.frames.length,0);
  }
});

test('failed correction or digest preserves previous exact reference', async () => {
  const {receive,log,close} = setup();
  assert.equal(await receive(operation()),true);
  const corrupt = delta.slice(); corrupt[21] ^= 1;
  for (const correction of [delta,corrupt])
    assert.equal(await receive(wire({sequence:2n,correction,pixels:raw})),false);
  const b = wire({sequence:2n,pixels:corrected});
  const pending = receive(b);
  b.set(wire({sequence:2n}));
  assert.equal(await pending,false);
  assert.equal(log.refresh,3);
  assert.equal(log.live,1);
  assert.equal(log.frames.length,1);
  assert.equal(await receive(operation({kind:'residual',base:1n,next:2n,data:delta})),true);
  close();
});

test('closing or losing permission during decode permanently stops delivery', async () => {
  for (const revoke of [true,false]) {
    let allowed = true;
    const r = setup({canView:()=>allowed});
    const pending = r.receive(wire({correction:delta}));
    if (revoke) allowed = false; else r.close();
    assert.equal(await pending,false);
    allowed = true;
    assert.equal(await r.receive(operation()),false);
    assert.equal(r.log.frames.length + r.log.refresh + r.log.live,0);
  }
});
