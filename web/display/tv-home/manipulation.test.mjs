import test from 'node:test';
import assert from 'node:assert/strict';
import {adjustment} from './manipulation.js';

function fixture(request, options = {}) {
  const states = [];
  const editor = adjustment({min:0,max:100,step:5,value:40,request,...options}, state => states.push(state));
  editor.open();
  return {editor, state:() => states.at(-1)};
}

test('preview snaps and clamps, live updates preserve draft until cancel', () => {
  let calls = 0;
  const {editor, state} = fixture(() => calls++);
  for (const [input,expected] of [[-12,0],[101,100],[73,75]]) {
    editor.preview(input);
    assert.equal(state().draft,expected);
  }
  editor.observe(30);
  assert.deepEqual(state(),{phase:'preview',draft:75,live:30});
  editor.close(); editor.open();
  assert.equal(state().draft,30);
  assert.equal(calls,0);
});

test('an acknowledgement does not change live state; a differing reading reconciles', async () => {
  const calls = [];
  const {editor,state} = fixture(async n => { calls.push(n); return {status:'acknowledged'}; });
  editor.preview(61);
  const pending = editor.submit();
  assert.equal(state().phase,'request');
  editor.preview(20); editor.submit();
  await pending;
  assert.deepEqual(state(),{phase:'acknowledged',draft:60,live:40});
  editor.close(); editor.open(); editor.submit();
  assert.deepEqual(calls,[60]);
  editor.observe(55);
  assert.deepEqual(state(),{phase:'reconciled',draft:55,live:55});
});

test('an early reading wins over late response', async () => {
  const {editor,state} = fixture(async () => ({status:'rejected'}));
  editor.preview(65);
  const pending = editor.submit();
  editor.observe(65);
  await pending;
  assert.deepEqual(state(),{phase:'confirmed',draft:65,live:65});
});

test('rejection and unknown outcomes preserve the live reading', async () => {
  for (const status of ['rejected','uncertain',undefined]) {
    const {editor,state} = fixture(async () => {
      if (!status) throw Error('offline');
      return {status};
    }, {min:0.1,step:0.1});
    editor.preview(0.1 + 0.2);
    await editor.submit();
    assert.deepEqual(state(),{phase:status ?? 'uncertain',draft:0.3,live:40});
  }
});
