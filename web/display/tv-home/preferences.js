import {assess} from './outcomes.js';

// Callers supply opaque catalogue keys and coarse topic codes, never display text.
const maxVotes = 64, maxTopics = 5, maxTrials = 60;
const empty = () => ({consent:true, votes:[], recent:[], trials:[]});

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
  return {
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
  let session = null;

  // Recheck consent on every operation so an old view cannot restore revoked data.
  function load() {
    try {
      const raw = guest ? session : storage.getItem(key);
      return raw ? decode(raw, audience) : null;
    } catch { return null; }
  }

  function save(data) {
    try {
      const raw = JSON.stringify(data);
      if (guest) session = raw;
      else storage.setItem(key, raw);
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
        if (guest) session = null;
        else storage.removeItem(key);
        return true;
      } catch { return false; }
    },
    reset: () => !!load() && save(empty()),
    read() {
      const {votes, recent} = load() ?? empty();
      return {votes:Object.fromEntries(votes), recent};
    },
    vote(id, value) {
      return update(data => {
        token(id);
        data.votes = data.votes.filter(([key]) => key !== id);
        if (value !== null) data.votes.push([id, rating(value)]);
        if (data.votes.length > maxVotes) data.votes.shift();
      });
    },
    choose(topic) {
      return update(data => {
        data.recent = [token(topic), ...data.recent.filter(t => t !== topic)].slice(0, maxTopics);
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
