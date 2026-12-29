// SPDX-License-Identifier: AGPL-3.0-only
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {captureLedger} from './ledger.js';

const scope={}, workload={};
const start={cameraWidth:1280,cameraHeight:720,cameraFrames:20,cameraEncoded:19,cameraSent:18,
  cameraBytes:20000,cameraDropped:2,cameraErrors:1,micErrors:3,micQueueDrops:3,
  micPackets:70,micBytes:7000,micLatencySamples:70,micLatencyMaxMs:20.4};
const end={...start,cameraFrames:50,cameraEncoded:49,cameraSent:48,cameraBytes:120000,
  micPackets:120,micBytes:12000,micLatencySamples:120,micLatencyMaxMs:40.2};
const interval={scope,workload,start,end,bytes:4000000,elapsedMs:1000,now:1000};
const resources={observedMs:1000,linkBps:840000,audioBps:30000,freeBytes:4000000};
const query={scope,workload,now:1001,resources};

test('interval deltas, cumulative peak, measured and reserved audio, host memory',()=>{
  const ledger=captureLedger();
  const p=ledger.observe(interval);
  assert.deepEqual(p,{scope,workload,width:1280,height:720,observedMs:1000,expiresMs:61000,
    compatible:true,bps:800000,audioBps:40000,bytes:4000000,samples:50,micDrops:0,
    elapsedMs:1000,cameraBytes:100000,micBytes:5000,cameraFrames:30,cameraEncoded:30,
    cameraErrors:0,micErrors:0,maxAgeMs:41,cameraSent:30,cameraDropped:0,micPackets:50});
  p.compatible=false;
  ledger.profiles()[0].bps=Infinity;
  assert.equal(ledger.choose(query),'hd');
  for(const change of [{linkBps:839999},{audioBps:40001},{freeBytes:3999999},{observedMs:1002},
    {observedMs:undefined},{scope:{}},{workload:{}}])
    assert.equal(ledger.choose({...query,resources:{...resources,...change}}),null);
  assert.equal(ledger.choose({...query,resources:null}),null);
  assert.equal(ledger.choose({...query,now:6000}),null);
  assert.equal(ledger.choose({...query,now:61000,resources:{...resources,observedMs:61000}}),null);
});

test('failed, ambiguous and malformed intervals fence previous success',()=>{
  for(const change of [{end:null},{start:null},{elapsedMs:0},{elapsedMs:NaN},{bytes:0},{now:1000},
    ...[{micLatencySamples:119},{micLatencyMaxMs:80},{micLatencyMaxMs:20},{micQueueDrops:4},
      {micPackets:70},{micErrors:4},{cameraErrors:2},{cameraDropped:3},{cameraBytes:100},
      {cameraSent:18},{cameraEncoded:NaN},{cameraWidth:640},{closed:true},{micBytes:undefined}]
      .map(fields=>({end:{...end,...fields}}))]){
    const ledger=captureLedger();
    ledger.observe(interval);
    ledger.observe({...interval,now:1001,...change});
    ledger.observe({...interval,now:999});
    assert.equal(ledger.choose(query),null,JSON.stringify(change));
    ledger.observe({...interval,now:1002});
    assert.equal(ledger.choose({...query,now:1002}),'hd');
  }
});

test('compact needs permission; failures and admission are isolated by size and context',()=>{
  const ledger=captureLedger();
  const compact={cameraWidth:640,cameraHeight:360};
  ledger.observe({...interval,start:{...start,...compact},end:{...end,...compact}});
  assert.equal(ledger.choose(query),null);
  const reduce={...query,canReduce:()=>true};
  assert.equal(ledger.choose(reduce),'compact');
  ledger.observe(interval);
  assert.equal(ledger.choose(reduce),'hd');
  for(const change of [{scope:{}},{workload:{}}]){
    assert.equal(ledger.choose({...reduce,...change}),null);
    ledger.observe({...interval,...change,end:null,now:1001});
    assert.equal(ledger.choose(reduce),'hd');
  }
  ledger.observe({...interval,end:null,now:1001});
  assert.equal(ledger.choose(reduce),'compact');
  assert.equal(captureLedger().choose(reduce),null);
});

test('retain only the latest observation per key and at most sixteen keys',()=>{
  const ledger=captureLedger();
  ledger.observe(interval);
  for(let i=0;i<20;i++)ledger.observe({...interval,scope:i+1});
  assert.equal(ledger.profiles().length,16);
  assert.equal(ledger.choose(query),null);
  assert.equal(ledger.choose({...query,scope:20}),'hd');
});
