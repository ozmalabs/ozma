import test from 'node:test';
import assert from 'node:assert/strict';
import {createPreferences} from './preferences.js';
import {shortlist} from './discovery.js';

function local() {
  const data = new Map();
  return {data, getItem:key => data.get(key) ?? null,
    setItem:(key,value) => data.set(key,value), removeItem:key => data.delete(key)};
}
const blank = {votes:{}, recent:[]};
const visit = {intent:'explore', variant:'adaptive', choice:'explicit', interrupted:false};

test('opt in per audience, reset while enabled, revoke across views and reloads', () => {
  const store = local();
  const solo = createPreferences(store, 'solo'), shared = createPreferences(store, 'shared');
  assert.equal(solo.enabled(), false);
  for (const result of [solo.vote('1','like'), solo.choose('art'), solo.record(visit), solo.reset()])
    assert.equal(result, false);
  assert.deepEqual(solo.read(), blank);
  assert.equal(store.data.size, 0);
  solo.enable();
  solo.vote('1','like');
  solo.choose('art');
  solo.record(visit);
  assert.equal(shared.enabled(), false);
  shared.enable();
  shared.vote('1','hide');
  const reload = createPreferences(store, 'solo');
  assert.equal(reload.enabled(), true);
  reload.enable();
  assert.deepEqual(reload.read(), {votes:{1:'like'}, recent:['art']});
  assert.equal(reload.summary().count, 1);
  reload.reset();
  assert.equal(solo.enabled(), true);
  assert.deepEqual(solo.read(), blank);
  assert.equal(solo.summary().count, 0);
  solo.choose('music');
  reload.revoke();
  assert.equal(solo.choose('art'), false);
  assert.equal(createPreferences(store, 'solo').enabled(), false);
  assert.deepEqual(shared.read(), {votes:{1:'hide'}, recent:[]});
  shared.revoke();
  assert.equal(store.data.size, 0);
});

test('guest never accesses storage and snapshots cannot mutate preferences', () => {
  let accesses = 0;
  const store = new Proxy({}, {get() { accesses++; }});
  const guest = createPreferences(store, 'guest');
  guest.enable();
  guest.choose('music');
  guest.record(visit);
  const snapshot = guest.read();
  snapshot.recent.length = 0;
  const items = ['art','music'].map((topic,i) => ({id:String(i), topic, minutes:1, available:true}));
  assert.equal(shortlist(items, {minutes:2, ...guest.read()})[0].topic, 'music');
  assert.equal(guest.summary().overall['explore/guest/adaptive'].visits, 1);
  assert.equal(createPreferences(store,'guest').enabled(), false);
  guest.revoke();
  assert.deepEqual(guest.read(), blank);
  assert.equal(accesses, 0);
});

test('bounded votes and unique choices, explicit undo, no inferred observations', () => {
  const p = createPreferences(local(), 'shared');
  p.enable();
  for (let i=0; i<65; i++) p.vote(String(i), 'like');
  assert.equal(Object.keys(p.read().votes).length, 64);
  assert.equal(p.read().votes[0], undefined);
  p.vote('1','hide');
  assert.equal(p.read().votes[1], 'hide');
  p.vote('1',null);
  assert.equal(p.read().votes[1], undefined);
  for (const t of ['a','b','c','d','e','f','c']) p.choose(t);
  assert.deepEqual(p.read().recent, ['c','f','e','d','b']);
  assert.equal(p.summary().count, 0);
});

test('rolling trial halves preserve variants, chronology and unknown outcomes across reload', () => {
  const store = local(), p = createPreferences(store,'solo');
  p.enable();
  p.record({...visit, worthwhile:'no'});
  for (let i=0; i<30; i++) p.record({...visit, variant:'stable', worthwhile:'yes'});
  for (let i=0; i<30; i++) p.record({...visit, elapsedSeconds:20});
  const {count, overall, earlier, later} = createPreferences(store,'solo').summary();
  assert.equal(count, 60);
  assert.equal(earlier['explore/solo/stable'].worthwhile.yes, 30);
  assert.deepEqual(later['explore/solo/adaptive'].worthwhile, {yes:0,no:0,unknown:30});
  assert.deepEqual(overall['explore/solo/adaptive'].elapsedSeconds, {samples:30,total:600});
  assert.equal(overall['explore/solo/adaptive'].visits, 30);
});

test('reject malformed inputs, raw media, identities and audience overrides', () => {
  const store = local(), p = createPreferences(store,'solo');
  assert.throws(() => createPreferences(store,'person'), TypeError);
  p.enable();
  const before = [...store.data];
  for (const extra of [{title:'private'}, {userId:'x'}, {audience:'shared'}, {presses:-1}])
    assert.throws(() => p.record({...visit,...extra}), TypeError);
  for (const code of ['__proto__','a'.repeat(65),'https://media','a title', {id:'1'}]) {
    assert.throws(() => p.vote(code,'like'), TypeError);
    assert.throws(() => p.choose(code), TypeError);
  }
  assert.throws(() => p.vote('1','bad'), TypeError);
  assert.deepEqual([...store.data], before);
});

test('missing consent, damaged records and inaccessible storage fail closed', () => {
  const store = local(), p = createPreferences(store,'solo');
  p.enable();
  const [key] = store.data.keys();
  for (const raw of ['{', JSON.stringify({votes:[], recent:['art'], trials:[]}),
    JSON.stringify({consent:true, votes:[], recent:[], trials:[{...visit,title:'private'}]})]) {
    store.setItem(key,raw);
    assert.equal(p.enabled(), false);
    assert.deepEqual(p.read(), blank);
  }
  const blocked = createPreferences(null,'solo');
  assert.equal(blocked.enable(), false);
  assert.equal(blocked.revoke(), false);
});
