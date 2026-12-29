// Snapshot a finite choice set. No clock, attention tracking or automatic refresh.
export function shortlist(items, {minutes, votes = {}, recent = [], limit = 3, variant = 'adaptive'}) {
  if (!['stable','adaptive'].includes(variant) || !Number.isFinite(minutes) || minutes <= 0 ||
      !Number.isInteger(limit) || limit < 1 || limit > 3) throw new RangeError('Invalid discovery options');
  if (variant === 'stable') recent = [];
  const eligible = items.filter(i => i.available === true && i.minutes > 0 &&
    i.minutes <= minutes && votes[i.id] !== 'hide');
  const liked = new Set(items.filter(i => votes[i.id] === 'like').map(i => i.topic));
  const result = [];
  while (eligible.length && result.length < limit) {
    const score = i => (liked.has(i.topic) ? 3 : 0) + (recent.includes(i.topic) ? 1/(1+recent.indexOf(i.topic)) : 0)
      - (votes[i.id] === 'like' ? 2 : 0) - (result.some(r => r.topic === i.topic) ? 4 : 0);
    eligible.sort((a,b) => score(b)-score(a));
    const item = eligible.shift();
    const why = liked.has(item.topic) ? `You liked ${item.topic}` : recent.includes(item.topic)
      ? `Recently chose ${item.topic}` : `Fits ${minutes} min`;
    result.push({...item,why});
  }
  return result;
}
