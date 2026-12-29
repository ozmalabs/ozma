// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import {execFileSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

// Use the endpoint's Python Playwright installation and a real secure localhost
// context (IndexedDB, structured cloning of BigInt and WebCrypto digests).
async function exercise(reload){
  const {durableRecording}=await import('./durable.js');
  const {encodeOperation}=await import('./operations.js');
  function assert(ok){if(!ok)throw Error('assertion failed');}
  async function rejects(fn,pattern){
    try {await fn();} catch(e){if(pattern.test(e.message))return;throw e;}
    throw Error('expected rejection '+pattern);
  }
  class Reconstruction {
    seed(_,data){this.data=data.slice();}
    replace(base,next,x,y,w,h,data){this.data.set(data);}
    pixels(){return this.data.slice();}
    free(){}
  }
  let grant=true;
  const open=(id,options)=>durableRecording({id,scope:'mirror',canView:s=>s==='mirror'&&grant,
    width:1,height:1,tile:1,epoch:1n,revision:1n,Reconstruction,expiresAt:Date.now()+60000,...options});
  const resume=(id,options)=>open(id,{reopen:true,...options});
  const hash=async bytes=>new Uint8Array(await crypto.subtle.digest('SHA-256',bytes));
  async function event(n,seed=n===1){
    const data=Uint8Array.of(n,0,0,255),next=BigInt(n);
    const op=encodeOperation({kind:seed?'seed':'replace',epoch:1n,next,base:seed?0n:next-1n,width:1,height:1,data});
    const bytes=new Uint8Array(96+op.length),v=new DataView(bytes.buffer);
    v.setBigUint64(0,next);bytes.set(await hash(await hash(data)),8);v.setUint32(40,0xc0000001);
    v.setBigUint64(48,next*3n);v.setUint32(60,op.length);bytes.set(await hash(op),64);bytes.set(op,96);
    return {data:bytes.buffer};
  }
  const events=await Promise.all([1,2,3,4,5,6,7,8].map(n=>event(n,[1,3,6].includes(n))));
  const size=events[0].data.byteLength;
  if(!reload){
    const writer=await open('stream',{maxFrames:5});
    for(const {data} of events.slice(0,7)){
      assert(writer.record({data}));new Uint8Array(data).fill(0);
    }
    await writer.flush();await writer.close();return;
  }
  await rejects(()=>resume('stream',{scope:'other',canView:()=>true}),/unavailable/);
  await rejects(()=>resume('stream',{epoch:2n}),/unavailable/);
  const reader=await resume('stream');
  const info=reader.stats();
  assert(info.first===3n&&info.last===7n&&info.bytes===5*size&&String(info.anchors)==='3,6');
  assert(!reader.record(events[7]));
  let exportAllowed=true;
  const exported=[];
  const span={from:3n,to:5n,canExport:s=>s==='mirror'&&exportAllowed,
    write(n,bytes){assert(new DataView(bytes).getBigUint64(0)===n);exported.push(n);exportAllowed=false;}};
  await rejects(()=>reader.exportSpan({...span,from:4n}),/export/);
  await rejects(()=>reader.exportSpan(span),/withdrawn/);
  await rejects(()=>reader.exportSpan(span),/export/);
  assert(String(exported)==='3');
  await rejects(()=>reader.replay({from:2n,onFrame(){}}),/range/);
  await rejects(()=>reader.replay({from:4n,updatesOnly:true,onFrame(){}}),/anchor/);
  const seen=[];
  assert(await reader.replay({from:5n,to:7n,onFrame:f=>{
    assert(f.tick===3n*f.sequence&&f.pixels[0]===Number(f.sequence));seen.push(f.sequence);
  }})===3&&String(seen)==='5,6,7');
  assert(await reader.replay({updatesOnly:true,onFrame:f=>assert(f.updates[0].pixels[0]===Number(f.sequence))})===5);
  await reader.withdraw();assert(reader.stats().closed);
  await rejects(()=>resume('stream'),/unavailable/);
  const small=await open('small',{maxBytes:2*size});
  for(const e of events.slice(0,5))small.record(e);
  assert(small.stats().bytes===0);assert(small.record(events[5]));await small.close();
  const one=await resume('small');assert(one.stats().first===6n&&one.stats().frames===1);
  grant=false;assert(one.stats().closed);await one.withdraw();grant=true;
  await rejects(()=>resume('small'),/unavailable/);
  const bad=await open('bad');bad.record(events[0]);new Uint8Array(events[1].data)[8]^=1;
  bad.record(events[1]);bad.record(events[2]);await bad.close();
  const damaged=await resume('bad');
  assert(await damaged.replay({from:3n,onFrame:f=>assert(f.sequence===3n)})===1);
  await rejects(()=>damaged.replay({onFrame:f=>assert(f.sequence===1n)}),/digest/);
  await rejects(()=>resume('bad'),/unavailable/);
  const gap=await open('gap');gap.record(events[0]);assert(!gap.record(events[2]));await gap.withdraw();
  await rejects(()=>resume('gap'),/unavailable/);
  const active=await open('active');active.record(events[0]);active.record(await event(2));await active.close();
  const playing=await resume('active');let calls=0;
  await rejects(()=>playing.replay({onFrame(){calls++;return playing.withdraw();}}),/withdrawn/);
  assert(calls===1);await rejects(()=>resume('active'),/unavailable/);
  const queued=await open('queued');queued.record(events[0]);queued.record(await event(2));
  const withdrawal=queued.withdraw();assert(!queued.record(events[2]));await withdrawal;
  await rejects(()=>resume('queued'),/unavailable/);
  const now=Date.now;
  const expired=await open('expiry');expired.record(events[0]);await expired.close();
  Date.now=()=>now()+120000;
  await rejects(()=>resume('expiry'),/unavailable/);
  Date.now=now;await rejects(()=>resume('expiry'),/unavailable/);
  const db=await new Promise(resolve=>{indexedDB.open('ozma-regional-recordings').onsuccess=e=>resolve(e.target.result);});
  for(const store of ['records','archives']){
    const count=await new Promise(resolve=>{db.transaction(store).objectStore(store).count().onsuccess=e=>resolve(e.target.result);});
    assert(count===0);
  }
  db.close();
}

test('localhost durable regional archive survives reload, seeks, bounds and erases',()=>{
  execFileSync('python3',['-c',`
import http.server, os, sys, threading
from playwright.sync_api import sync_playwright
class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self,*args): pass
server=http.server.ThreadingHTTPServer(('127.0.0.1',0),Handler)
threading.Thread(target=server.serve_forever,daemon=True).start()
exercise=sys.stdin.read()
with sync_playwright() as pw:
    browser=getattr(pw,os.getenv('OV_ARCHIVE_BROWSER','firefox')).launch()
    page=browser.new_page()
    page.goto('http://127.0.0.1:%d/'%server.server_port)
    page.evaluate(exercise,False)
    page.reload()
    page.evaluate(exercise,True)
    browser.close()
`],{cwd:fileURLToPath(new URL('.',import.meta.url)),input:exercise.toString()});
});
