import test from 'node:test';
import assert from 'node:assert/strict';
import {assess} from './outcomes.js';

const visit = {intent:'explore', audience:'solo', variant:'adaptive', choice:'explicit', interrupted:false};
test('time spent and automatic continuation cannot establish endorsement',()=>{
  const report=assess([
    {...visit,elapsedSeconds:7200,choice:'automatic',overshootSeconds:1800},
    {...visit,elapsedSeconds:3600,worthwhile:'yes',reached:'yes'},
    {...visit,elapsedSeconds:600,worthwhile:'no',reached:'yes'},
    {...visit,choice:'none',worthwhile:'yes',elapsedSeconds:5},
  ])['explore/solo/adaptive'];
  assert.deepEqual(report.worthwhile,{yes:2,no:1,unknown:1});
  assert.deepEqual(report.reached,{yes:2,no:0,unknown:2});
  assert.deepEqual(report.choices,{explicit:2,automatic:1,none:1});
  assert.deepEqual(report.overshootSeconds,{samples:1,total:1800});
});
test('separate tasks, variants and audiences, including a successful exit',()=>{
  const result=assess([visit,{...visit,variant:'stable'}, {...visit,audience:'shared'},
    {...visit,intent:'stop',choice:'none',reached:'yes',worthwhile:'yes',presses:1},
    {...visit,intent:'room',interrupted:true}]);
  assert.equal(Object.keys(result).length,5);
  assert.equal(result['room/solo/adaptive'].interruptions,1);
  assert.equal(result['stop/solo/adaptive'].worthwhile.yes,1);
});
test('reject raw identity, content or invalid values',()=>{
  for (const extra of [{title:'private'}, {userId:'x'}, {presses:-1}, {worthwhile:true}]) {
    assert.throws(()=>assess([{...visit,...extra}]),TypeError);
  }
});
