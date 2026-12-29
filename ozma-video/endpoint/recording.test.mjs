// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import {createHash,webcrypto} from 'node:crypto';
import {encodeOperation} from './operations.js';
import {regionalRecording} from './recording.js';
import {catchupReceiver} from './catchup.js';

globalThis.crypto??=webcrypto;
const hash=data=>createHash('sha256').update(data).digest();
class Reconstruction {
  seed(_,data){this.data=data.slice();}
  replace(base,next,x,y,w,h,data){this.data.set(data);}
  pixels(){return this.data.slice();}
  free(){}
}
const make=options=>regionalRecording({scope:'mirror',canView:s=>s==='mirror',width:1,height:1,tile:1,
  epoch:1n,revision:1n,Reconstruction,...options});
function event(n,seed=n===1){
  const data=Uint8Array.of(n,0,0,255),next=BigInt(n);
  const operation=encodeOperation({kind:seed?'seed':'replace',epoch:1n,next,base:seed?0n:next-1n,width:1,height:1,data});
  const bytes=new Uint8Array(96+operation.length),v=new DataView(bytes.buffer);
  v.setBigUint64(0,next);bytes.set(hash(hash(data)),8);v.setUint32(40,0xc0000001);
  v.setBigUint64(48,next*3n);v.setUint32(60,operation.length);bytes.set(hash(operation),64);bytes.set(operation,96);
  return {data:bytes.buffer};
}

test('catchup preserves decoder history, fences stale grants and rejects gaps',async()=>{
  let replay=true,live=true;
  const seen=[];
  const options={Reconstruction,width:1,height:1,tile:1,epoch:1n,revision:1n,
    canReplay:()=>replay,canView:()=>live,onFrame:(f,mode)=>seen.push([f.pixels[0],mode])};
  const r=catchupReceiver(options);
  assert.ok(r.append(event(1).data));assert.ok(r.append(event(2).data));
  assert.ok(await r.drain());replay=false;
  assert.ok(r.append(event(3).data));assert.ok(await r.drain());
  assert.deepEqual(seen,[[1,false],[2,false],[3,true]]);
  assert.ok(r.append(event(4).data));live=false;
  assert.equal(await r.drain(),false);assert.equal(r.stats().bytes,0);assert.equal(seen.length,3);
  live=true;replay=true;
  for(const o of [{maxFrames:1},{maxBytes:event(1).data.byteLength},{}]){
    const c=catchupReceiver({...options,...o});assert.ok(c.append(event(1).data));
    assert.equal(c.append(event(Object.keys(o).length?2:3).data),false);
    assert.equal(c.stats().closed,true);
  }
});

test('private capture, skipped ticks, seek preroll, original positions and repeat playback',async()=>{
  const r=make();
  for(let n=1;n<=6;n++){
    const e=event(n,n===1||n===3);
    assert.equal(r.record(e),true);
    new Uint8Array(e.data).fill(0);
  }
  assert.deepEqual(r.stats().anchors,[1n,3n]);
  const seen=[];
  assert.equal(await r.replay({from:4n,to:5n,onFrame:async f=>seen.push([f.sequence,f.tick,f.pixels[0]])}),2);
  assert.deepEqual(seen,[[4n,12n,4],[5n,15n,5]]);
  await assert.rejects(r.replay({from:4n,updatesOnly:true,onFrame(){}}),/anchor/);
  assert.equal(await r.replay({updatesOnly:true,onFrame:f=>assert.equal(f.updates[0].pixels[0],Number(f.sequence))}),6);
});

test('byte and position bounds discard whole groups and resume only on seeds',async()=>{
  const size=event(1).data.byteLength;
  for(const limit of [{maxBytes:2*size},{maxFrames:2}]){
    const r=make(limit);
    for(let n=1;n<=3;n++)r.record(event(n,n!==2));
    assert.deepEqual(r.stats(),{closed:false,first:3n,last:3n,anchors:[3n],bytes:size,frames:1});
    await assert.rejects(r.replay({from:2n,onFrame(){}}),/range/);
    r.record(event(4));assert.equal(r.record(event(5)),false);
    assert.equal(r.stats().bytes,0);assert.equal(r.record(event(6)),false);
    assert.equal(r.record(event(7,true)),true);
    assert.equal(await r.replay({onFrame:f=>assert.equal(f.sequence,7n)}),1);
  }
});

test('bad framing, nonclocked messages, gaps, duplicates and non-increasing ticks close capture',()=>{
  for(const e of [event(3),event(1),{data:new ArrayBuffer(50)},...[
    v=>v.setUint32(40,1),v=>v.setBigUint64(48,3n),v=>v.setUint32(60,500),v=>v.setUint32(56,1)
  ].map(edit=>{const e=event(2);edit(new DataView(e.data));return e;})]){
    const r=make();r.record(event(1));assert.equal(r.record(e),false);
    assert.equal(r.stats().closed,true);assert.equal(r.stats().bytes,0);
  }
});

test('damaged operation or frame digest never reaches consumer; independent seek skips older damage',async()=>{
  for(const offset of [8,96]){
    const r=make(),bad=event(2);new Uint8Array(bad.data)[offset]^=1;
    r.record(event(1));r.record(bad);r.record(event(3,true));
    assert.equal(await r.replay({from:3n,onFrame:f=>assert.equal(f.sequence,3n)}),1);
    const seen=[];
    await assert.rejects(r.replay({onFrame:f=>seen.push(f.sequence)}),/damaged|digest/);
    assert.deepEqual(seen,[1n]);assert.equal(r.stats().bytes,0);
  }
});

test('scope mismatch and authority exceptions are terminal; withdrawal during digest fences output',async()=>{
  for(const options of [{scope:'other'},{canView(){throw Error();}},{canView:()=>1}]){
    const r=make(options);assert.equal(r.record(event(1)),false);assert.equal(r.stats().closed,true);
  }
  let grant=true,calls=0;
  const r=make({canView:()=>grant});r.record(event(1));
  const pending=r.replay({onFrame:()=>calls++});grant=false;
  await assert.rejects(pending,/withdrawn/);grant=true;
  assert.equal(calls,0);assert.equal(r.record(event(1)),false);
  const other=make();other.record(event(1));other.record(event(2));
  await assert.rejects(other.replay({onFrame(){calls++;other.withdraw();}}),/withdrawn/);
  assert.equal(calls,1);assert.equal(other.stats().bytes,0);
});
