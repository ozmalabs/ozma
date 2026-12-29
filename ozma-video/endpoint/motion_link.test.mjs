// SPDX-License-Identifier: AGPL-3.0-only
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {webcrypto} from 'node:crypto';
import {motionLink} from './motion_link.js';
import {mediaWindow} from './resources.js';

test('media window reserves link capacity and reacts to stale data or audio pressure',()=>{
  const budget={freeBytes:4096,packetBytes:1024,linkBps:8192000,audioBps:0,deadlineMs:10,
    processMs:1,micPending:0,micAgeMs:0,observedMs:10,expiresMs:20};
  assert.equal(mediaWindow(budget,15),4);
  assert.equal(mediaWindow({...budget,audioBps:6144000},15),2);
  assert.equal(mediaWindow({...budget,micPending:3},15),1);
  assert.equal(mediaWindow(budget,20),1);
  assert.equal(mediaWindow({...budget,freeBytes:1023},15),0);
  assert.equal(mediaWindow({...budget,processMs:10},15),0);
  assert.throws(()=>mediaWindow({...budget,micAgeMs:NaN},15));
});

globalThis.crypto ??= webcrypto;

async function fixture(windowSize) {
  const link=new EventTarget(),reports=[],errors=[],seen=[];
  let allowed=true,release,started;
  const ready=new Promise(resolve=>started=resolve);
  const pause=new Promise(resolve=>release=resolve);
  link.close=()=>{};
  link.send=ack=>reports.push(ack);
  const client=motionLink({link,windowSize,width:1,height:1,epoch:1n,revision:1n,
    TemporalReceiver:class {seed(){} free(){}},canView:()=>allowed,
    onError:e=>errors.push(e.message),onFrame:async ({sequence})=>{
      seen.push(sequence);started();await pause;
    }});
  const packet=new Uint8Array(45);
  packet.set(new Uint8Array(await crypto.subtle.digest('SHA-256',packet.subarray(41))),9);
  function send(n) {
    new DataView(packet.buffer).setBigUint64(1,BigInt(n));
    link.dispatchEvent(new MessageEvent('message',{data:packet.slice().buffer}));
  }
  send(1);await ready;
  return {client,send,release,seen,reports,errors,withdraw:()=>{allowed=false;}};
}

test('withdrawal while a callback is pending discards the queued picture',async()=>{
  const f=await fixture(2);
  f.send(2);f.withdraw();f.release();
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(f.client.stats().closed,true);
  assert.deepEqual(f.seen,[1n]);assert.deepEqual(f.reports,[]);assert.deepEqual(f.errors,[]);
});

test('sender exceeding the window closes the bounded receiver',async()=>{
  const f=await fixture(2);
  f.send(2);f.send(3);f.release();
  assert.equal(f.client.stats().peakPending,1);
  assert.equal(f.client.stats().closed,true);
  assert.deepEqual(f.errors,['motion window overflow']);assert.deepEqual(f.reports,[]);
});
