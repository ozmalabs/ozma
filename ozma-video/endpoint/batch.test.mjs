import test from 'node:test';
import assert from 'node:assert/strict';
import {planBatch,batchDispatcher,representationJob,representationStream} from './graph.js';

const capacity={computeUs:100,bytes:200,bps:300,encodes:1,decodes:2};
const encode={computeUs:50,bytes:100,bps:0,encodes:1,decodes:0};
function viewer(id,shared=encode){
  return {id,limits:{latencyMs:10,bps:150,bytes:200,exact:true},routes:[{
    id:'relay',site:'relay',compatible:true,authorized:true,exact:true,networkMs:1,
    operations:['encode'],resources:{encode:1,encodeMs:2,observedMs:0,expiresMs:10},
    work:[shared,{computeUs:20,bytes:50,bps:100,encodes:0,decodes:1}]}]};
}
const run=(jobs,reserved={bps:100})=>planBatch({jobs,capacity,reserved,nowMs:1});
test('continuous stream fences decoder generations, repairs independently and enforces elapsed deadline',async()=>{
  let now=1;const seen=[],clock=()=>now,dispatcher=batchDispatcher({capacity,clock});
  const s=representationStream({dispatcher,clock,canView:()=>true,profiles:{lookup:()=>true},present:v=>!!seen.push(v)});
  const base={...viewer('a').routes[0],resources:{encode:1,encodeMs:1,observedMs:0,expiresMs:100},
    base:null,maxError:0,ready:true,lease:()=>true};
  const raw={...base,kind:'raw',networkMs:4,prepare:()=>0};
  const avc={...base,kind:'avc',profile:{codec:1},reference:{},prepare:()=>1};
  const send=(sequence,offer)=>s.deliver({epoch:1n,sequence,offers:[offer,raw],limits:{...viewer('a').limits,maxError:0}});
  assert.equal(await send(1n,avc),'avc');
  assert.equal(await send(2n,{...avc,base:1n}),'avc');
  assert.equal(await send(3n,{...avc,base:2n,reference:{}}),'raw');
  assert.equal(await send(4n,{...avc,prepare:()=>null}),'raw');
  assert.equal(await send(5n,{...avc,prepare:()=>{now=20;return 1;}}),null);
  s.close();assert.equal(await send(6n,avc),null);assert.deepEqual(seen,[1,1,0,0]);
});
test('execute shared acquisition once and recheck provider grant after preparation',async()=>{
  const d=batchDispatcher({capacity,clock:()=>1});let executions=0,live=true;
  const op={...encode,lease:()=>live,execute:()=>++executions};
  const jobs=['a','b'].map(id=>{
    const j=viewer(id,op);Object.assign(j,{stream:{},epoch:1n,sequence:1n});
    Object.assign(j.routes[0],{kind:'regional',base:null,lease:()=>true,prepare:once=>once(op),commit:v=>v===1});return j;
  });
  assert.deepEqual(await d.submit(jobs),['regional','regional']);assert.equal(executions,1);
  for(const j of jobs)j.sequence++;
  op.execute=()=>{live=false;return 1;};
  assert.deepEqual(await d.submit(jobs),[null,null]);assert.equal(d.usage().bytes,0);
});
test('representation transitions require current profile and reference evidence',async()=>{
  const d=batchDispatcher({capacity,clock:()=>1}),stream={},v=viewer('x');
  let allowed=0;
  const dispatch=sequence=>d.submit([representationJob({stream,epoch:1n,sequence,
    limits:{...v.limits,maxError:0},commit:()=>true,profiles:{lookup:({codec})=>allowed===codec},
    offers:['temporal','avc','hevc','av1','progressive','spatial'].map((kind,i)=>({...v.routes[0],
      kind,ready:true,maxError:0,profile:{codec:i},width:128,height:128,base:i?null:4n,
      networkMs:i,lease:()=>true,prepare:()=>kind}))})]);
  for(const [i,kind] of ['progressive','avc','hevc','av1','temporal'].entries()){
    allowed=i;assert.deepEqual(await dispatch(BigInt(i+1)),[kind]);
  }
});
test('lease withdrawal during work, overlapping admission and independent repair',async()=>{
  let now=1,release;
  const d=batchDispatcher({capacity,reserved:{bps:100},clock:()=>now}),seen=[];
  const request=id=>{const job=viewer(id);Object.assign(job,{stream:{},epoch:1n,sequence:1n});
    Object.assign(job.routes[0],{kind:'avc',base:null,lease:()=>true,prepare:()=>id,commit:v=>!!seen.push(v)});return job;};
  const a=request('a'),b=request('b');
  a.routes[0].prepare=()=>new Promise(r=>release=r);
  const running=d.submit([a,b]);
  assert.equal(await d.submit([request('c')]),null);
  d.revoke(a.stream);release('a');assert.deepEqual(await running,[null,'avc']);
  assert.deepEqual(seen,['b']);assert.equal(d.usage().encodes,0);
  b.sequence=2n;b.routes[0].base=0n;assert.equal(await d.submit([b]),null);
  b.routes[0].base=1n;assert.deepEqual(await d.submit([b]),['avc']);
  b.sequence=3n;b.routes[0].base=2n;b.routes[0].prepare=()=>{now=10;return 'late';};
  assert.deepEqual(await d.submit([b]),[null]);assert.deepEqual(seen,['b','b']);
});
test('revisit a faster private encoder when a later viewer requires the shared one',()=>{
  const a=viewer('a'),b=viewer('b');
  a.routes.unshift({...a.routes[0],networkMs:0,id:'private',work:[{...encode},a.routes[0].work[1]]});
  assert.deepEqual(run([a,b]).chosen.map(x=>x.route),['relay','relay']);
});
test('scoped shared encoding with independent links and audio reservation',()=>{
  const a=viewer('a'),b=viewer('b');
  assert.deepEqual(run([a,b]).free,{computeUs:10,bytes:0,bps:0,encodes:0,decodes:0});
  assert.equal(run([a,b],{bps:101}),null);
  assert.equal(run([a,viewer('c',{...encode})]),null);
  assert.equal(run([{...viewer('probe'),optional:true},a,b]).chosen.length,2);
});
test('reject stale, incompatible, unauthorized, inexact or over-budget work',()=>{
  for(const change of [{resources:{expiresMs:1,observedMs:0}},{compatible:false},{authorized:false},{exact:false},{work:[{}]}]){
    const a=viewer('a');Object.assign(a.routes[0],change);assert.equal(run([a]),null);
  }
  assert.equal(run([viewer('a')],{bytes:201}),null);
});
