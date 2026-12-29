import {test} from 'node:test';
import assert from 'node:assert/strict';
import {captureAdmission} from './adaptation.js';

test('capture admission is scoped, reserves audio and fences newer failures',()=>{
  const hd={width:1280,height:720,scope:{},workload:{},observedMs:1,expiresMs:11,
    compatible:true,samples:400,micDrops:0,maxAgeMs:40,bps:700,bytes:800};
  const compact={...hd,width:640,height:360,bps:300,bytes:300};
  const choose=(options={})=>captureAdmission({...hd,now:10,profiles:[hd,compact],linkBps:800,audioBps:100,
    freeBytes:800,canReduce:()=>true,...options});
  assert.equal(choose(),'hd');assert.equal(choose({audioBps:101}),'compact');
  assert.equal(choose({profiles:[hd,compact,{...hd,observedMs:2,micDrops:1}]}),'compact');
  for(const opts of [{scope:{}},{workload:{}},{now:11},{freeBytes:299},{linkBps:799,canReduce:()=>false},
    {profiles:[{...hd,compatible:false}]},{profiles:[{...hd,maxAgeMs:80}]}])assert.equal(choose(opts),null);
});
