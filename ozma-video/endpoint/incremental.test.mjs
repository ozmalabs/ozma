// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {batchDispatcher} from './graph.js';
import {decoderProfiles} from './profiles.js';
import {hybridReceiver} from './hybrid.js';
import {operationReceiver,encodeOperation} from './operations.js';
import {incrementalCatalogue} from './incremental.js';

const epoch=7n,width=16,height=16,dimensions={width,height};
const black=Uint8Array.from({length:1024},(_,i)=>i%4===3?255:0);
const marked=black.slice();marked[0]=255;
const digest=p=>createHash('sha256').update(p).digest('hex');
const limits={latencyMs:50,exact:true,maxError:0,bytes:8192,bps:100000};
const capacity={computeUs:5000,bytes:8192,bps:100000,encodes:0,decodes:1};
const canView=()=>true;
// Node substitutes only the native decoder and WASM pixel storage.
class Reconstruction {
  seed(_,p){this.data=p.slice();}
  replace(base,next,x,y,w,h,p){this.data.set(p,0);}
  pixels(){return this.data.slice();}
  free(){this.data=null;}
}
const stream=Buffer.from('AAAAAWdCwB/ZHsBEAAADAAQAAAMAyDxgySAAAAABaMuDyyAAAAFliIQK8mKAAKe+','base64');
function packet(sequence){
  const bytes=Buffer.alloc(68+stream.length);
  bytes.write('OVC1');bytes[4]=1;
  bytes.writeBigUInt64BE(epoch,8);bytes.writeBigUInt64BE(sequence,16);
  bytes.writeUInt16BE(width,24);bytes.writeUInt16BE(height,26);
  bytes.writeUInt32BE(stream.length,28);bytes.write(digest(black),36,'hex');bytes.set(stream,68);
  return bytes;
}
const decode=async({data})=>Buffer.from(data).equals(stream)?black:null;
async function conventional(sequence){
  let result;
  const rx=hybridReceiver({...dimensions,Reconstruction,decode,canView,onFrame:f=>result=f});
  try{return await rx.receive(packet(sequence))?result:null;}finally{rx.close();}
}
function regional(sequence){
  let result;
  const rx=operationReceiver({...dimensions,Reconstruction,canView,onPicture:f=>result=f});
  try{
    const base=sequence-1n;
    if(!rx.receive(encodeOperation({kind:'seed',epoch,next:base,...dimensions,data:black})))return null;
    return rx.receive(encodeOperation({kind:'replace',epoch,base,next:sequence,width:1,height:1,
      data:marked.slice(0,4)}))?result:null;
  }finally{rx.close();}
}
function route(id,kind='regional'){
  return {id,kind,reference:{},profile:{codec:1},site:'browser',ready:true,lease:canView,maxError:0,
    networkMs:kind==='avc'?1:3,operations:['decode'],work:[capacity],
    resources:{observedMs:0,expiresMs:100,decode:1,decodeMs:1}};
}
function setup(options={}){
  let now=1;
  const clock=()=>now,seen=[],dispatcher=batchDispatcher({capacity,clock});
  const profiles=decoderProfiles({Reconstruction,decode,now:clock,ttlMs:10});
  const c=incrementalCatalogue({...dimensions,epoch,clock,dispatcher,profiles,canView,
    present:f=>!!seen.push(f),...options});
  const send=(sequence,frames,p=marked)=>c.deliver({sequence,frames,digest:digest(p),limits});
  return {...c,profiles,seen,send,time:n=>now=n};
}
const frame=({id,reference},sequence,base=null,prepare=()=>regional(sequence))=>({id,reference,base,prepare});

test('live profile probe and regional operation verification switch on one stream without negotiation',async()=>{
  const c=setup(),avc=route('camera','avc'),tiles=route('screen');
  const camera=n=>frame(avc,n,null,()=>conventional(n));
  assert.ok(c.apply({revision:1,upsert:[avc]}));
  assert.equal(await c.send(1n,[camera(1n)],black),null);
  assert.ok(await c.profiles.probe({...dimensions,bytes:packet(1n)}));
  assert.equal(await c.send(1n,[camera(1n)],black),'avc');
  assert.ok(c.apply({revision:2,upsert:[tiles]}));
  assert.equal(await c.send(2n,[frame(tiles,2n,1n)]),null);
  assert.equal(await c.send(2n,[frame(tiles,2n)],black),null);
  assert.equal(await c.send(2n,[frame(tiles,2n)]),'regional');
  assert.equal(await c.send(3n,[camera(3n)],black),'avc');
  c.time(11);
  assert.equal(await c.send(4n,[camera(4n),frame(tiles,4n)]),'regional');
  assert.deepEqual(c.seen.map(f=>f.sequence),[1n,2n,3n,4n]);
  assert.deepEqual(c.seen[1].pixels,marked);
});

test('stale codec prediction never reaches decoder even with a matching profile and base',async()=>{
  const c=setup(),r=route('camera','avc'),reset=route('camera','avc');
  assert.ok(await c.profiles.probe({...dimensions,bytes:packet(1n)}));
  assert.ok(c.apply({revision:1,upsert:[r]}));
  assert.equal(await c.send(1n,[frame(r,1n,null,()=>conventional(1n))],black),'avc');
  assert.ok(c.apply({revision:2,upsert:[reset]}));
  let calls=0;
  for(const candidate of [r,reset]){
    const prediction=frame(candidate,2n,1n,()=>{calls++;return conventional(2n);});
    assert.equal(await c.send(2n,[prediction],black),null);
  }
  assert.equal(calls,0);
  assert.equal(await c.send(2n,[frame(reset,2n,null,()=>conventional(2n))],black),'avc');
});

test('resource refresh preserves generation; reset and withdrawal require independent anchors',async()=>{
  const c=setup(),r=route('screen');
  assert.ok(c.apply({revision:1,upsert:[r]}));
  assert.equal(await c.send(1n,[frame(r,1n)]),'regional');
  assert.ok(c.apply({revision:2,upsert:[{...r,networkMs:4}]}));
  assert.equal(await c.send(2n,[frame(r,2n,1n)]),'regional');
  const reset=route(r.id);
  assert.ok(c.apply({revision:3,upsert:[reset]}));
  assert.equal(await c.send(3n,[frame(r,3n)]),null);
  assert.equal(await c.send(3n,[frame(reset,3n,2n)]),null);
  assert.equal(await c.send(3n,[frame(reset,3n)]),'regional');
  assert.ok(c.apply({revision:4,withdraw:[r.id]}));
  assert.ok(c.apply({revision:5,upsert:[reset]}));
  assert.equal(await c.send(4n,[frame(reset,4n,3n)]),null);
});

test('bounded atomic deltas, stale revisions, selective withdrawal and independent viewer expiry',async()=>{
  const a=setup({capacity:2}),b=setup(),r=route('r'),s=route('s');
  for(const c of [a,b])assert.ok(c.apply({revision:1,upsert:[r,s]}));
  for(const delta of [{revision:3},{revision:1},{revision:2,upsert:[route('extra')]},
    {revision:2,withdraw:['s'],upsert:[r,r]},{revision:2,withdraw:['s'],upsert:[s]}])
    assert.equal(a.apply(delta),false);
  assert.ok(a.apply({revision:2,withdraw:['r']}));
  assert.equal(await a.send(1n,[frame(r,1n)]),null);
  assert.equal(await b.send(1n,[frame(r,1n)]),'regional');
  assert.equal(await a.send(1n,[frame(s,1n)]),'regional');
  s.resources.expiresMs=200;a.time(100);
  assert.equal(await a.send(2n,[frame(s,2n)]),null);
  assert.ok(a.apply({revision:3,upsert:[route('x'),route('y')].map(v=>({...v,resources:s.resources}))}));
});

test('withdrawal, replacement, expiry, grant loss and close fence pending preparation',async()=>{
  for(const action of ['withdraw','replace','expire','deny','close']){
    let allowed=true,release;
    const c=setup({canView:()=>allowed}),r=route('screen');
    r.resources.expiresMs=10;
    c.apply({revision:1,upsert:[r]});
    const pending=c.send(1n,[frame(r,1n,null,()=>new Promise(resolve=>release=resolve))]);
    if(action==='withdraw')c.apply({revision:2,withdraw:[r.id]});
    if(action==='replace')c.apply({revision:2,upsert:[r]});
    if(action==='expire')c.time(10);
    if(action==='deny')allowed=false;
    if(action==='close')c.close();
    release(regional(1n));
    assert.equal(await pending,null,action);assert.equal(c.seen.length,0);
  }
});
