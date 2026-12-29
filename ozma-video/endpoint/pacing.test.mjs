import test from 'node:test';
import assert from 'node:assert/strict';
import {pacedChannel} from './pacing.js';

test('whole pictures, old-rate credit and pause',()=>{
  let now=0,calls=0;
  const path=pacedChannel({send(){calls++;return true;}},{bps:8000,burstBytes:100,clock:()=>now});
  const frame=[new Uint8Array(40),new Uint8Array(60)];
  assert.equal(path.send(frame),true);
  now=50;
  path.setRate(16000);
  assert.equal(path.send(frame),false);
  now=75;
  assert.equal(path.send(frame),true);
  path.setRate(0);
  now=9000;
  path.setRate(8000);
  assert.equal(path.send(frame),false);
  now+=100;
  assert.equal(path.send(frame),true);
  assert.equal(calls,3);
  assert.deepEqual(path.stats(),{bps:8000,sentBytes:300,rejected:2});
  now--;
  assert.throws(()=>path.send(frame),RangeError);
});
