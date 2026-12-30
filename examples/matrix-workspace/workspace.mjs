import { project } from '../../web/display/mesh-hci.js';

const spec = {
  policy: {
    visibility: { home: 'Room' }, adaptation: { fixed: 'Fixed' },
    defaults: { room: 'home' },
  },
  activities: {
    window: { label: 'Window', detail: 'Design review' },
    camera: { label: 'Camera', detail: 'Work table' },
  },
  profiles: {
    room: { rows: [{ title: 'View only', items: ['window', 'camera'] }] },
  },
};

export function start(now, { requireCamera = false } = {}) {
  return { state: 'Offered', deadline: now + 30 * 60_000, requireCamera };
}

export function advance(offer, now, event) {
  if (['Expired', 'Withdrawn'].includes(offer.state)) return offer;
  if (now >= offer.deadline) return { ...offer, state: 'Expired' };
  if (event === 'withdraw') return { ...offer, state: 'Withdrawn' };
  if (event === 'replace') return { ...offer, state: offer.requireCamera ? 'Withdrawn' : 'Replaced' };
  return offer;
}

export function presentation({ state }) {
  const ids = state === 'Offered' ? ['window', 'camera'] : state === 'Replaced' ? ['window'] : [];
  return projectTiles(ids);
}

// The bilateral demo requires both tiles. Only an already-reviewed receiver
// projection belongs here; a Matrix room event cannot supply admission.
export function requiredGroup(ids) {
  return projectTiles(Array.isArray(ids) && ids.length === 2 &&
    ids[0] === 'window' && ids[1] === 'camera' ? ids : []);
}

function projectTiles(ids) {
  const scene = project(spec, {
    profile: 'room', audience: 'shared', adaptation: 'fixed', admitted: new Set(ids),
  });
  return scene?.rows.flatMap(row => row.items.map(id => ({
    id, ...spec.activities[id], mode: row.title,
  }))) ?? [];
}
