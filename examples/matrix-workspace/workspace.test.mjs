import test from 'node:test';
import assert from 'node:assert/strict';
import { start, advance, presentation } from './workspace.mjs';

const initial = start(100);
const replacement = advance(initial, 500, 'replace');

test('shared projection contains only the two illustrative view-only activities', () => {
  assert.deepEqual(presentation(initial), [
    { id: 'window', label: 'Window', detail: 'Design review', mode: 'View only' },
    { id: 'camera', label: 'Camera', detail: 'Work table', mode: 'View only' },
  ]);
  assert.deepEqual(presentation({ state: 'Unknown' }), []);
});

test('replacement removes the camera without extending the offer', () => {
  assert.equal(replacement.state, 'Replaced');
  assert.equal(replacement.deadline, initial.deadline);
  assert.deepEqual(presentation(replacement), presentation(initial).slice(0, 1));
});

for (const offer of [initial, replacement]) {
  test(`${offer.state}: expiry at exactly 30 minutes wins over actions and late updates`, () => {
    assert.equal(offer.deadline, 1_800_100);
    assert.equal(advance(offer, offer.deadline - 1).state, offer.state);
    for (const action of [undefined, 'replace', 'withdraw']) {
      const expired = advance(offer, offer.deadline, action);
      assert.equal(expired.state, 'Expired');
      assert.deepEqual(presentation(expired), []);
      assert.equal(advance(expired, 101, 'replace'), expired);
    }
    assert.equal(advance(offer, offer.deadline + 5000).state, 'Expired');
  });

  test(`${offer.state}: withdrawal clears the projection and stays withdrawn`, () => {
    const withdrawn = advance(offer, 600, 'withdraw');
    assert.equal(withdrawn.state, 'Withdrawn');
    assert.deepEqual(presentation(withdrawn), []);
    assert.equal(advance(withdrawn, 700, 'replace'), withdrawn);
    assert.equal(advance(withdrawn, offer.deadline), withdrawn);
  });
}
