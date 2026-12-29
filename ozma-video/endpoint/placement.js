const sites = new Set(['browser', 'origin', 'relay']);

function validCost(value) {
  return Number.isFinite(value) && value >= 0;
}

// A boolean grant permits one operation; a slot count can cover several.
function granted(value, needed) {
  return value === true ? needed === 1 : Number.isSafeInteger(value) && value >= needed;
}

function score(candidate, nowMs, limits) {
  if (candidate?.authorized !== true || !sites.has(candidate.site)) return null;
  const { resources, operations, networkMs, bps, bytes, exact } = candidate;
  if (!validCost(resources?.observedMs) || resources.observedMs > nowMs ||
      !validCost(resources.expiresMs) || nowMs >= resources.expiresMs ||
      !Array.isArray(operations) || !validCost(networkMs) ||
      !validCost(bps) || bps > limits.bps || !validCost(bytes) || bytes > limits.bytes ||
      typeof exact !== 'boolean' || (limits.exact && !exact)) return null;

  let latency = networkMs;
  let encodes = 0;
  let decodes = 0;
  for (const operation of operations) {
    switch (operation) {
      case 'encode':
        if (!granted(resources.encode, ++encodes)) return null;
        break;
      case 'decode':
        if (!granted(resources.decode, ++decodes)) return null;
        break;
      case 'process': break;
      default: return null;
    }
    const cost = resources[`${operation}Ms`];
    if (!validCost(cost)) return null;
    latency += cost;
  }
  if (latency > limits.latencyMs) return null;
  return [Number(operations.length !== 0), latency, bps, bytes];
}

/**
 * Return the original eligible candidate or null. Observations are valid on
 * [observedMs, expiresMs). Limits are inclusive. Prefer compatible forwarding,
 * then lower total latency, bandwidth and memory, retaining input order on ties.
 * Each call uses only the supplied snapshot and grants.
 */
export function selectPlacement({ nowMs, candidates, limits }) {
  if (!validCost(nowMs) || !Array.isArray(candidates) || !validCost(limits?.latencyMs) ||
      !validCost(limits.bps) || !validCost(limits.bytes) || typeof limits.exact !== 'boolean') {
    return null;
  }
  let chosen = null;
  let best = null;
  for (const candidate of candidates) {
    const rank = score(candidate, nowMs, limits);
    if (!rank) continue;
    const difference = best && rank.findIndex((value, i) => value !== best[i]);
    if (!best || (difference !== -1 && rank[difference] < best[difference])) {
      chosen = candidate;
      best = rank;
    }
  }
  return chosen;
}
