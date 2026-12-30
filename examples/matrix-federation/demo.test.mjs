import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import test from 'node:test';
import { requiredGroup } from '../matrix-workspace/workspace.mjs';

test('partial or unexpected required groups stay blank', () => {
  for (const ids of [null, ['camera'], ['window'], ['window', 'window'],
    ['window', 'camera', 'desktop']]) assert.deepEqual(requiredGroup(ids), []);
});

test('Bob projects only complete, currently admitted groups', () => {
  const trace = JSON.parse(execFileSync(process.env.PYTHON || 'python3', ['-B', 'demo.py'], {
    cwd: new URL('.', import.meta.url), timeout: 60_000,
  }));
  const scenarios = ['withdraw', 'replace', 'restart', 'partition', 'disconnect'];
  assert.deepEqual(trace.map(row => row.step), scenarios.flatMap(action => [
    'pending', 'approved and retried', action, 'delayed success', 'receiver restart',
  ]));
  for (const { step, tiles } of trace) {
    const visible = requiredGroup(tiles);
    assert.deepEqual(visible.map(tile => tile.id), tiles);
    assert.equal(visible.length, step === 'approved and retried' ? 2 : 0);
    assert.ok(visible.every(tile => tile.mode === 'View only'));
  }
});
