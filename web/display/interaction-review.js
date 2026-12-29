// Operator-run worksheet helpers. No persistence, participant identifiers or telemetry.
const designs = ['baseline', 'still', 'fluid'];
const dimensions = ['appeal', 'control', 'enjoyment', 'comfort'];

// All six orders balance position and the immediately preceding condition.
export function reviewOrder(slot, repeat = false) {
  if (!Number.isSafeInteger(slot) || slot < 0) throw new RangeError('Invalid review slot');
  const order = [0, 1, 2].map(i => designs[(slot % 3 + i) % 3]);
  return (slot % 6 >= 3) !== repeat ? order.reverse() : order;
}

export function summarizeDesigns(observations) {
  const groups = new Map();
  const allowed = new Set(['surface', 'design', 'visit', 'success', 'wrongTurns', 'interrupted', ...dimensions]);
  for (const row of observations) {
    const {surface, design, visit, success, wrongTurns, interrupted} = row;
    if (!['home', 'workbench'].includes(surface) || !designs.includes(design) ||
        !['first', 'return'].includes(visit) || ![true, false, null].includes(success) ||
        !Number.isSafeInteger(wrongTurns) || wrongTurns < 0 || typeof interrupted !== 'boolean' ||
        Object.keys(row).some(k => !allowed.has(k))) throw new TypeError('Invalid observation');
    const key = `${surface}/${visit}/${design}`;
    if (!groups.has(key)) groups.set(key, {
      attempts: 0, completed: 0, unknown: 0, interruptions: 0, wrongTurns: 0,
      ratings: Object.fromEntries(dimensions.map(k => [k, [0, 0, 0, 0, 0]])),
    });
    const group = groups.get(key);
    group.attempts++;
    group.completed += Number(success === true);
    group.unknown += Number(success === null);
    group.interruptions += Number(interrupted);
    group.wrongTurns += wrongTurns;
    for (const name of dimensions) {
      const rating = row[name];
      if (rating == null) continue;
      if (!Number.isInteger(rating) || rating < 1 || rating > 5) throw new RangeError('Expected 1–5');
      group.ratings[name][rating - 1]++;
    }
  }
  return Object.fromEntries(groups);
}
