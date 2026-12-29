import test from 'node:test';
import assert from 'node:assert/strict';
import {shortlist} from './discovery.js';

const items=['art','art','science','music'].map((topic,i)=>({topic,id:String(i),minutes:10+i,available:true}));
test('most recent matching choice wins within a budget, after explicit votes',()=>{
  const opts={minutes:15,recent:['music','science','art']};
  assert.deepEqual(shortlist(items,opts).map(i=>i.topic),['music','science','art']);
  assert.equal(shortlist(items,{...opts,votes:{0:'like'}})[0].topic,'art');
});
test('stable comparison honours the same limits and hides without a topic boost',()=>{
  const opts={variant:'stable',minutes:13,recent:['music'],votes:{1:'hide'}};
  assert.deepEqual(shortlist(items,opts).map(i=>i.id),['0','2','3']);
  assert.deepEqual(shortlist(items,{...opts,variant:'adaptive'}).map(i=>i.id),['3','0','2']);
  assert.throws(()=>shortlist(items,{...opts,limit:100}),RangeError);
});
test('time, availability and explicit exclusions outrank implicit preference',()=>{
  assert.deepEqual(shortlist([...items,{...items[0],id:'x',available:false}],
    {minutes:11,votes:{0:'hide'},recent:['music','art']}).map(i=>i.id),['1']);
});
test('next visit reflects choices without mutating previous shortlist',()=>{
  const first=shortlist(items,{minutes:15});
  const next=shortlist(items,{minutes:15,recent:['music']});
  assert.deepEqual(first.map(i=>i.id),['0','2','3']);
  assert.equal(next[0].id,'3');
  assert.equal(next[0].why,'Recently chose music');
  assert.equal(shortlist(items,{minutes:15,votes:{0:'like'},recent:['music']})[0].id,'1');
});
