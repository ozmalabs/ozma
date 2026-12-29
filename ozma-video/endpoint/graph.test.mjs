import test from 'node:test';
import assert from 'node:assert/strict';
import { executionGraph } from './graph.js';

const limits={latencyMs:5,bps:10,bytes:20,exact:true};
const candidate={id:'source',site:'origin',operations:[],networkMs:1,bps:10,bytes:20,
  exact:true,resources:{observedMs:1,expiresMs:10}};

test('immediate forwarding, refresh and teardown',()=>{
  let now=2;
  const calls=[];
  const graph=executionGraph({clock:()=>now,limits,routes:[{candidate,authorized:()=>true,
    dispatch:value=>{calls.push(value);return true;}}]});
  assert.equal(graph.submit(1),'source');
  now=10;
  assert.equal(graph.submit(2),null);
  assert.equal(graph.observe('source',{observedMs:11,expiresMs:20}),false);
  assert.equal(graph.observe('source',{observedMs:10,expiresMs:20}),true);
  assert.equal(graph.observe('source',candidate.resources),false);
  assert.equal(graph.submit(3),'source');
  graph.close();
  assert.equal(graph.submit(4),null);
  assert.deepEqual(calls,[1,3]);
});

test('permission changes between selection and execution',()=>{
  let calls=0;
  const graph=executionGraph({clock:()=>2,limits,routes:[{candidate,authorized:()=>++calls===1,
    dispatch:()=>assert.fail('stale permission')}]});
  assert.equal(graph.submit(0),null);
  assert.equal(calls,2);
});
