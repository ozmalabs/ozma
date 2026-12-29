import test from 'node:test';
import assert from 'node:assert/strict';
import {reviewOrder, summarizeDesigns} from './interaction-review.js';

test('counterbalances six orders and reverses the order on return', () => {
  const orders = Array.from({length:6}, (_,i) => reviewOrder(i));
  assert.equal(new Set(orders.map(o=>o.join())).size,6);
  orders.forEach((o,i)=>assert.deepEqual(reviewOrder(i,true),[...o].reverse()));
  assert.throws(()=>reviewOrder(-1));
});

const row = {surface:'home', design:'fluid', visit:'first', success:null, wrongTurns:1, interrupted:false, appeal:5};
test('keeps perceived appeal, task evidence and repeat visits independent', () => {
  const groups = summarizeDesigns([row,{...row, visit:'return', appeal:2, success:true},
    {...row,surface:'workbench',interrupted:true},{...row,design:'still'}]);
  assert.equal(Object.keys(groups).length,4);
  assert.equal(groups['home/first/fluid'].unknown,1);
  assert.equal(groups['home/return/fluid'].completed,1);
  assert.deepEqual(groups['home/return/fluid'].ratings.appeal,[0,1,0,0,0]);
  assert.deepEqual(groups['home/first/fluid'].ratings.control,[0,0,0,0,0]);
  assert.equal(groups['workbench/first/fluid'].interruptions,1);
  for (const invalid of [{name:'person'},{comfort:6},{success:'yes'},{wrongTurns:-1}]) {
    assert.throws(()=>summarizeDesigns([{...row,...invalid}]));
  }
});
