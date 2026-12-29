import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createPreferences,createWorkspace,createFeedbackPreferences} from './preferences.js';
import {resolveLayout} from './layout.js';
import {shortlist} from './discovery.js';

function local() {
  const data = new Map();
  return {data, getItem:key => data.get(key) ?? null,
    setItem:(key,value) => data.set(key,value), removeItem:key => data.delete(key)};
}
const blank = {votes:{}, recent:[]};
const visit = {intent:'explore', variant:'adaptive', choice:'explicit', interrupted:false};
const spec = JSON.parse(readFileSync(new URL('./profiles.json',import.meta.url)));
const settings = {profile:'combine',sections:['tv','gaming'],start:'pc',visibility:'home',
  adaptation:'explicit',look:'evening',composition:'grid',still:true,artwork:false};

test('solo Home is an explicit snapshot; forget leaves discovery consent alone', () => {
  const store=local(), home=createWorkspace(store,'solo',spec);
  store.setItem('ozma.home.preview.v2.solo',JSON.stringify(settings));
  assert.equal(home.read(),null);
  assert.equal(home.save(settings),true);
  const reload=createWorkspace(store,'solo',spec);
  reload.read().sections.reverse();
  assert.deepEqual(home.read(),settings);
  const discovery=createPreferences(store,'solo');
  assert.equal(discovery.enabled(),false);
  discovery.enable();
  discovery.choose('art');
  assert.equal(reload.forget(),true);
  assert.equal(home.read(),null);
  assert.deepEqual(discovery.read().recent,['art']);
  assert.equal(store.data.size,1);
});

test('non-solo workspaces never touch storage, even with valid settings', () => {
  let accesses=0;
  const store=new Proxy({}, {get() { accesses++; }});
  for (const audience of ['guest','shared','unknown',undefined]) {
    const home=createWorkspace(store,audience,spec);
    assert.equal(home.save(settings),false);
    assert.equal(home.read(),null);
    assert.equal(home.forget(),false);
  }
  assert.equal(accesses,0);
});

test('Home validates both directions against current profiles, rows, appearance and policy', () => {
  const store=local(), home=createWorkspace(store,'solo',spec);
  assert.ok(home.save({...settings,profile:'favourites',start:''}));
  const [[key,raw]] = store.data;
  assert.deepEqual(JSON.parse(raw),{consent:true,settings:{...settings,profile:'favourites',start:''}});
  for (const patch of [{profile:'constructor'},{sections:['tv']},{sections:['tv','unknown']},
    {start:'custom'},{start:'weather'},{look:['studio']},{composition:'free'},{still:1},{artwork:null},
    {visibility:'unknown'},{adaptation:'unknown'},{activity:'movie'},{recent:['art']},{userId:'me'}]) {
    const bad={...settings,...patch};
    store.setItem(key,raw);
    assert.equal(home.save(bad),false);
    assert.equal(store.getItem(key),raw);
    store.setItem(key,JSON.stringify({consent:true,settings:bad}));
    assert.equal(home.read(),null);
  }
  for (const invalid of ['{',JSON.stringify({settings}),JSON.stringify({consent:true,settings,trials:[]}),
    ' '.repeat(2048)+raw]) {
    store.setItem(key,invalid);
    assert.equal(home.read(),null);
  }
  const blocked=createWorkspace(null,'solo',spec);
  assert.equal(blocked.read(),null);
  assert.equal(blocked.save(settings),false);
  assert.equal(blocked.forget(),false);
});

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

test('guest never accesses storage or learns even in memory', () => {
  let accesses = 0;
  const store = new Proxy({}, {get() { accesses++; }});
  const guest = createPreferences(store, 'guest');
  for (const attempt of [guest.enable(),guest.choose('music'),guest.choose('music',30),
    guest.vote('1','like'),guest.record(visit),guest.reset()]) assert.equal(attempt,false);
  const items = ['art','music'].map((topic,i) => ({id:String(i), topic, minutes:1, available:true}));
  assert.equal(shortlist(items, {minutes:2, ...guest.read()})[0].topic, 'art');
  assert.equal(guest.summary().count, 0);
  assert.equal(createPreferences(store,'guest').enabled(), false);
  guest.revoke();
  assert.deepEqual(guest.read(), blank);
  assert.equal(accesses, 0);
});

test('only consented choices influence the same time budget next visit; favourites stay fixed',()=>{
  const store=local(), p=createPreferences(store,'solo'), home=createWorkspace(store,'solo',spec);
  home.save({...settings,profile:'favourites',start:'app:kodi'});
  const layout=()=>resolveLayout(spec,{...home.read(),audience:'solo'});
  const before=layout();
  const items=['art','music'].map(topic=>({topic,id:topic,minutes:10,available:true}));
  assert.equal(p.choose('music',30),false);
  p.enable();
  assert.equal(p.choose('music',31),false);
  const first=p.read(30);
  assert.ok(p.choose('music',30));
  assert.deepEqual(first,blank);
  const next=createPreferences(store,'solo');
  const top=minutes=>shortlist(items,{minutes,...next.read(minutes)})[0].topic;
  assert.equal(top(30),'music');
  assert.equal(top(15),'art');
  assert.deepEqual(layout(),before);
  next.reset();
  assert.equal(top(30),'art');
  p.choose('music',30);
  next.revoke();
  assert.equal(p.choose('music',30),false);
  assert.equal(top(30),'art');
  assert.deepEqual(layout(),before);
});

test('independent solo feedback settings fail closed and Forget Home removes both',()=>{
  const store=local(), p=createFeedbackPreferences(store,'solo');
  const off={tactile:false,sound:false};
  assert.deepEqual(p.read(),off);
  assert.ok(p.save(true,false));
  assert.deepEqual(createFeedbackPreferences(store,'solo').read(),{tactile:true,sound:false});
  assert.ok(p.save(false,true));
  assert.equal(createPreferences(store,'solo').enabled(),false);
  for (const audience of ['guest','shared','unknown']) {
    const other=createFeedbackPreferences(store,audience);
    assert.deepEqual(other.read(),off);
    assert.equal(other.save(true,true),false);
  }
  assert.deepEqual(p.read(),{tactile:false,sound:true});
  const [key]=store.data.keys();
  store.setItem(key,'{"tactile":1,"sound":true}');
  assert.deepEqual(p.read(),off);
  p.save(true,true);
  assert.ok(createWorkspace(store,'solo',spec).forget());
  assert.deepEqual(p.read(),off);
  assert.equal(store.data.size,0);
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
