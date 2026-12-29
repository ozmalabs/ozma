import test from 'node:test';
import assert from 'node:assert/strict';
import {startPicture,deliverStartup} from './startup.js';
import {webcrypto} from 'node:crypto';
globalThis.crypto??=webcrypto;

const raw={kind:'raw',bytes:65536,ready:true,exact:true,scratchBytes:0,decodeMs:0};
const progressive={...raw,kind:'progressive',bytes:30000,decodeMs:4,observedMs:1,expiresMs:20,
  preview:{error:15,bytes:6000,decodeMs:1}};
const codec={...progressive,kind:'codec',profile:{codec:3,error:63,profile:1},bytes:17874,decodeMs:9,
  preview:{error:63,bytes:847,decodeMs:2}};
const base={frame:{width:128,height:128},canView:()=>true,offers:[raw,progressive,codec],now:10,
  linkBps:8000000,maxBytes:65536,memoryBytes:131072,deadlineMs:100};

test('startup falls back on integrity failure and rechecks authority before commit',async()=>{
  const raw=new Uint8Array(65536),header=new Uint8Array(12);
  const view=new DataView(header.buffer);view.setUint32(0,0x4f5a5031);view.setUint32(4,128,true);view.setUint32(8,128,true);
  const digest=Buffer.from(await crypto.subtle.digest('SHA-256',raw)).toString('hex');
  let count=0,free=0,allowed=true;
  const config={...base,frame:{...base.frame,digest},raw,deadlineMs:500,
    representations:[{records:[header,...Array.from({length:4},()=>Uint8Array.of(0))],cost:progressive}],
    ProgressiveReceiver:class {apply(){return new Uint8Array(65536).fill(1);}free(){free++;}},
    canView:()=>allowed,onFrame:()=>count++};
  assert.equal(await deliverStartup(config),'raw');assert.equal(count,1);assert.equal(free,1);
  const pending=deliverStartup(config);allowed=false;
  assert.equal(await pending,null);assert.equal(count,1);
  allowed=true;
  assert.equal(await deliverStartup({...config,raw:null}),null);assert.equal(count,1);
});

test('startup uses fresh evidence and explicit tolerance without probing',()=>{
  assert.equal(startPicture(base).kind,'progressive');
  const verified={...base,profiles:{lookup:p=>p.codec===3&&p.width===128}};
  assert.equal(startPicture(verified).kind,'codec');
  assert.equal(startPicture(verified).preview,false);
  assert.equal(startPicture({...verified,tolerance:15}).kind,'progressive');
  assert.equal(startPicture({...verified,tolerance:63}).visibleMs,2.847);
  assert.equal(startPicture({...verified,now:20}).kind,'raw');
  assert.equal(startPicture({...verified,linkBps:1e9}).kind,'raw');
  assert.equal(startPicture({...verified,deadlineMs:4,tolerance:63}),null);
  assert.equal(startPicture({...verified,canView:()=>false}),null);
});
test('a retained hint still requires resolution and current authority',()=>{
  const store={lookup:()=>true,resolve:()=>null};
  assert.equal(startPicture({...base,store}).kind,'progressive');
  store.resolve=()=>new Uint8Array(65536);
  assert.equal(startPicture({...base,store,linkBps:0}).kind,'retained');
  let live=true;
  store.resolve=()=>{live=false;return new Uint8Array(65536);};
  assert.equal(startPicture({...base,store,canView:()=>live}),null);
});
