// SPDX-License-Identifier: AGPL-3.0-only
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {continuousCapture} from './continuous.js';
import {captureLedger} from './ledger.js';

function fixture(t){
  let now=10000,tick;
  t.mock.method(Date,'now',()=>now);
  t.mock.method(performance,'now',()=>now);
  t.mock.method(globalThis,'setInterval',(fn,ms)=>{assert.equal(ms,1000);tick=fn;return 7;});
  t.mock.method(globalThis,'clearInterval',id=>{if(id===7)tick=null;});
  const scope={},workload={},ledger=captureLedger(),state={video:true,audio:true};
  const stats={cameraWidth:1280,cameraHeight:720,cameraFrames:0,cameraEncoded:0,cameraSent:0,
    cameraBytes:0,cameraDropped:0,cameraErrors:0,micErrors:0,micQueueDrops:0,
    micPackets:0,micBytes:0,micLatencySamples:0,micLatencyMaxMs:10};
  const f={scope,ledger,state,stats,grant:scope,allowed:true,errors:[],calls:0,status:'session',
    budget:{linkBps:839999,audioBps:30000,freeBytes:4000000},
    get running(){return !!tick;},
    step(change={},ms=1000){
      now+=ms;
      for(const k of ['cameraFrames','cameraSent','cameraEncoded'])stats[k]+=30;
      stats.cameraBytes+=100000;stats.micPackets+=50;stats.micBytes+=5000;stats.micLatencySamples+=50;
      Object.assign(stats,change);
      return tick?.();
    }};
  f.client={stats:()=>({...stats}),capture_state:()=>state,status:()=>f.status,
    reduce_camera_load(){f.calls++;return f.reduce?.();}};
  f.options={scope,workload,ledger,bytes:4000000,currentScope:()=>f.grant,canReduce:()=>f.allowed,
    resources:()=>({observedMs:now,...f.budget}),onError:e=>f.errors.push(e)};
  f.stop=continuousCapture(f.client,f.options);
  return f;
}

test('records HD; measured audio tips budget; only two consecutive intervals reduce once',async t=>{
  const f=fixture(t);
  await f.step();
  assert.equal(f.ledger.profiles()[0].bps,800000);
  f.budget.linkBps++;
  await f.step();
  f.budget.linkBps--;
  await f.step();
  assert.equal(f.calls,0);
  let finish;
  f.reduce=()=>new Promise(resolve=>{finish=resolve;});
  const pending=f.step();
  assert.equal(f.running,false);
  await f.step();finish();await pending;
  assert.equal(f.calls,1);assert.deepEqual(f.errors,[]);
  f.stop();f.stop();
});

test('stale, malformed, foreign resources, denied grants and failed observations break streaks',async t=>{
  const f=fixture(t);
  for(const change of [{observedMs:0},{observedMs:Infinity},{observedMs:1000000},{scope:{}},{workload:{}},
    {audioBps:NaN},{linkBps:0},{freeBytes:-1}]){
    await f.step();
    const budget=f.budget;f.budget={...budget,...change};
    if(change.observedMs===0)f.budget.observedMs=Date.now()-4000;
    await f.step();f.budget=budget;
  }
  for(const denied of [false,1,Promise.resolve(true)]){
    await f.step();f.allowed=denied;await f.step();f.allowed=true;
  }
  for(const change of [{cameraBytes:1},{micErrors:1},{cameraErrors:1},{micPackets:f.stats.micPackets}]){
    await f.step();await f.step(change);
  }
  await f.step();await f.step({},6000);await f.step();
  assert.equal(f.calls,0);assert.deepEqual(f.errors,[]);
  await f.step();assert.equal(f.calls,1);
});

for(const signal of ['micQueueDrops','cameraDropped','memory','backlog']){
  test(`sustained ${signal} pressure`,async t=>{
    const f=fixture(t);f.budget.linkBps=8000000;
    if(signal==='memory')f.budget.freeBytes--;
    for(let i=1;i<=2;i++){
      await f.step(signal==='memory'?{}:signal==='backlog'?{cameraEncoded:i*26}:{[signal]:i*2});
      assert.equal(f.calls,i-1);
    }
  });
}

for(const [name,change] of Object.entries({closed:f=>f.stats.closed=true,closing:f=>f.status='closing',
  failure:f=>f.state.errorCode='failed',inactive:f=>f.state.video=false,compact:f=>f.stats.cameraWidth=640,
  replaced:f=>f.grant={},revoked:f=>f.grant=null,stop:f=>f.stop(),
  reentrant:f=>Object.defineProperty(f,'allowed',{get(){f.grant=null;return true;}})})){
  test(`${name} disarms monitor`,async t=>{
    const f=fixture(t);await f.step();change(f);await f.step();
    assert.equal(f.running,false);assert.equal(f.calls,0);assert.deepEqual(f.errors,[]);
  });
}

test('failed reduction is reported once and never retried',async t=>{
  const f=fixture(t),error=Error('encoder failed');
  f.reduce=()=>Promise.reject(error);
  await f.step();await f.step();await f.step();
  assert.equal(f.calls,1);assert.deepEqual(f.errors,[error]);assert.equal(f.running,false);
});

test('missing guards and invalid settings fail before scheduling',t=>{
  const f=fixture(t);f.stop();
  for(const change of [{currentScope:null},{canReduce:true},{intervalMs:1},{resources:{}},{bytes:0}])
    assert.throws(()=>continuousCapture(f.client,{...f.options,...change}),TypeError);
  assert.equal(f.running,false);
});
