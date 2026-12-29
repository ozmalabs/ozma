import {assess} from './outcomes.js';
import {resolveLayout} from './layout.js';

export function createFeedbackPreferences(storage, audience) {
  const key = 'ozma.home.feedback.v1.solo';
  return {
    read() {
      const off = {tactile:false,sound:false};
      if (audience !== 'solo') return off;
      try {
        const value = JSON.parse(storage.getItem(key));
        return typeof value?.tactile === 'boolean' && typeof value.sound === 'boolean' &&
          Object.keys(value).length === 2 ? value : off;
      } catch { return off; }
    },
    save(tactile,sound) {
      if (audience !== 'solo' || typeof tactile !== 'boolean' || typeof sound !== 'boolean') return false;
      try {
        if (tactile || sound) storage.setItem(key,JSON.stringify({tactile,sound}));
        else storage.removeItem(key);
        return true;
      } catch { return false; }
    },
  };
}

// A single explicit snapshot, independent of discovery consent and observations.
export function createWorkspace(storage, audience, spec) {
  const key = 'ozma.home.workspace.v1.solo';
  const fields = ['profile','sections','start','visibility','adaptation','look','composition','still','artwork'];
  const known = (options, id) => typeof id === 'string' && Object.hasOwn(options,id);
  function valid(value) {
    if (!value || typeof value !== 'object' || Array.isArray(value) ||
        Object.keys(value).length !== fields.length || !fields.every(k => Object.hasOwn(value,k))) return false;
    const {profile,sections,start,visibility,adaptation,look,composition,still,artwork} = value;
    if (!(profile === 'combine' || known(spec.profiles,profile)) ||
        !Array.isArray(sections) || sections.length !== 2 ||
        !Array.from(sections).every(id => id !== 'quiet' && known(spec.profiles,id)) ||
        !known(spec.policy.visibility,visibility) || !known(spec.policy.adaptation,adaptation) ||
        !(look === '' || known(spec.looks,look)) || !['','feature','grid'].includes(composition) ||
        typeof still !== 'boolean' || typeof artwork !== 'boolean') return false;
    return start === '' || (start !== 'custom' && resolveLayout(spec,{profile,sections,audience})
      .rows.some(row => row.items.includes(start)));
  }
  return {
    read() {
      if (audience !== 'solo') return null;
      try {
        const raw = storage.getItem(key);
        if (!raw || raw.length > 2048) return null;
        const record = JSON.parse(raw);
        return record?.consent === true && Object.keys(record).length === 2 && valid(record.settings)
          ? record.settings : null;
      } catch { return null; }
    },
    save(settings) {
      if (audience !== 'solo') return false;
      try {
        if (!valid(settings)) return false;
        storage.setItem(key,JSON.stringify({consent:true,settings}));
        return true;
      } catch { return false; }
    },
    forget() {
      if (audience !== 'solo') return false;
      try {
        storage.removeItem(key);
        if (!createFeedbackPreferences(storage,audience).save(false,false)) return false;
        storage.removeItem('ozma.home.preview.v2.solo'); // Legacy automatic saves are never restored.
        return true;
      } catch { return false; }
    },
  };
}

// Callers supply opaque catalogue keys and coarse topic codes, never display text.
const maxVotes = 64, maxTopics = 5, maxTrials = 60;
const empty = () => ({consent:true, votes:[], recent:[], trials:[], budgets:{}});
const validBudget = minutes => [15,30,90].includes(minutes);

function token(value) {
  if (typeof value !== 'string' || !/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(value) ||
      Object.hasOwn(Object.prototype, value)) throw new TypeError('Invalid preference code');
  return value;
}

function rating(value) {
  if (value !== 'like' && value !== 'hide') throw new TypeError('Invalid vote');
  return value;
}

function trial(record, audience) {
  if (!record || typeof record !== 'object' || Array.isArray(record) ||
      ('audience' in record && record.audience !== audience)) throw new TypeError('Invalid trial');
  const copy = {...record};
  delete copy.audience;
  assess([{...copy, audience}]);
  return copy;
}

function decode(raw, audience) {
  const data = JSON.parse(raw);
  if (data?.consent !== true || !Array.isArray(data.votes) || data.votes.length > maxVotes ||
      !Array.isArray(data.recent) || data.recent.length > maxTopics ||
      !Array.isArray(data.trials) || data.trials.length > maxTrials) return null;
  const budgets = {};
  if ('budgets' in data) {
    if (!data.budgets || typeof data.budgets !== 'object' || Array.isArray(data.budgets)) return null;
    for (const [key,topics] of Object.entries(data.budgets)) {
      if (!['15','30','90'].includes(key) || !Array.isArray(topics) || topics.length > maxTopics) return null;
      budgets[key] = topics.map(token);
    }
  }
  return {
    budgets,
    consent:true,
    votes:data.votes.map(([id, value]) => [token(id), rating(value)]),
    recent:data.recent.map(token),
    trials:data.trials.map(record => trial(record, audience)),
  };
}

export function createPreferences(storage, audience) {
  if (!['solo','shared','guest'].includes(audience)) throw new TypeError('Invalid audience');
  const key = `tv-home.preferences.v1.${audience}`;
  const guest = audience === 'guest';

  // Recheck consent on every operation so an old view cannot restore revoked data.
  function load() {
    try {
      if (guest) return null;
      const raw = storage.getItem(key);
      return raw ? decode(raw, audience) : null;
    } catch { return null; }
  }

  function save(data) {
    try {
      const raw = JSON.stringify(data);
      if (guest) return false;
      storage.setItem(key, raw);
      return true;
    } catch { return false; }
  }

  function update(change) {
    const data = load();
    if (!data) return false;
    change(data);
    return save(data);
  }

  return {
    enable: () => !!load() || save(empty()),
    enabled: () => !!load(),
    revoke() {
      try {
        if (!guest) storage.removeItem(key);
        return true;
      } catch { return false; }
    },
    reset: () => !!load() && save(empty()),
    read(minutes) {
      const {votes, recent, budgets} = load() ?? empty();
      return {votes:Object.fromEntries(votes), recent:minutes === undefined ? recent :
        validBudget(minutes) ? budgets[minutes] ?? [] : []};
    },
    vote(id, value) {
      return update(data => {
        token(id);
        data.votes = data.votes.filter(([key]) => key !== id);
        if (value !== null) data.votes.push([id, rating(value)]);
        if (data.votes.length > maxVotes) data.votes.shift();
      });
    },
    choose(topic,minutes) {
      if (minutes !== undefined && !validBudget(minutes)) return false;
      return update(data => {
        const target = minutes === undefined ? data : data.budgets;
        const key = minutes ?? 'recent';
        target[key] = [token(topic), ...(target[key] ?? []).filter(t => t !== topic)].slice(0, maxTopics);
      });
    },
    record(observation) {
      return update(data => {
        data.trials.push(trial(observation, audience));
        if (data.trials.length > maxTrials) data.trials.shift();
      });
    },
    summary() {
      const trials = (load()?.trials ?? []).map(record => ({...record, audience}));
      const split = Math.floor(trials.length / 2);
      return {count:trials.length, overall:assess(trials), earlier:assess(trials.slice(0, split)),
        later:assess(trials.slice(split))};
    },
  };
}
