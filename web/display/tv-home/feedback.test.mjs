import test from 'node:test';
import assert from 'node:assert/strict';
import {navigationFeedback,browserFeedback} from './feedback.js';

const move={key:'ArrowRight',defaultPrevented:true,isTrusted:true,repeat:false};
const home={audience:'solo',visibility:'home',visible:true,interrupted:false,from:'film',to:'music'};
test('vetoes precede consent lookup and endpoint access',()=>{
  let accesses=0,state=home;
  const send=navigationFeedback({attention:()=>state,read:()=>{accesses++;return {};}});
  for (const change of [{repeat:true},{key:'Enter'},{isTrusted:false},{defaultPrevented:false}]) send({...move,...change});
  for (const change of [{to:'film'},{from:null},{to:null},{audience:'shared'},{audience:'guest'},
    {visibility:'quiet'},{visibility:'ambient'},{visible:false},{interrupted:true},{interrupted:undefined}]) {
    state={...home,...change};send(move);
  }
  assert.equal(accesses,0);
});

test('one bounded response per move, independent consent, endpoint veto and failure',()=>{
  let time=0,allowed=true;
  const calls=[], consent={};
  const endpoint={allows:channel=>channel==='sound'||allowed,
    tactile(){calls.push('tap');throw Error('unavailable');},sound(){calls.push('click');}};
  const send=navigationFeedback({attention:()=>home,read:()=>consent,endpoint,now:()=>time});
  send(move);
  consent.tactile=true;send(move);
  consent.sound=true;time=249;send(move);
  assert.deepEqual(calls,['tap']);
  time=250;send(move);
  allowed=false;time=500;send(move);
  consent.sound=false;time=750;send(move);
  assert.deepEqual(calls,['tap','tap','click','click']);
});

test('synthetic endpoint checks activation, top-level scope, capability and suspended output',()=>{
  let started=0,closed=0;
  const win={navigator:{userActivation:{isActive:true}}};
  win.top=win;
  const endpoint=browserFeedback(win);
  assert.equal(endpoint.allows('tactile'),false);
  assert.equal(endpoint.allows('sound'),false);
  win.AudioContext=class {
    state='suspended';sampleRate=48000;destination={};
    constructor(){win.context=this;}
    createBuffer(ch,n,rate){
      assert.equal(ch,1);assert.equal(n/rate,.012);
      return {getChannelData:()=>new Float32Array(n)};
    }
    createBufferSource(){return {connect(){},start(){started++;}};}
    async close(){closed++;}
  };
  assert.equal(endpoint.allows('sound'),true);
  endpoint.sound();assert.equal(started,0);
  win.context.state='running';endpoint.sound();assert.equal(started,1);
  win.context.state='interrupted';win.context.onstatechange();assert.equal(closed,1);
  win.navigator.userActivation.isActive=false;assert.equal(endpoint.allows('sound'),false);
  win.navigator.userActivation.isActive=true;win.top={};assert.equal(endpoint.allows('sound'),false);
});
