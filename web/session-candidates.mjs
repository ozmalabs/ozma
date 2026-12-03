// SPDX-License-Identifier: AGPL-3.0-only
//
// Browser-side session candidate selection.
//
// Session offers may carry host, server-reflexive and relay candidates on the
// offer and/or on each transport descriptor. A browser can only dial
// WebTransport origins: `https://` URLs, a secure descriptor, and no TURN
// allocation data. This module is pure so it can be tested with `node --test`;
// `main.js` clones the offer once per candidate and calls `OzmaClient.connect`.

const WEBTRANSPORT_MODES = new Set(['quic', 'webtransport']);

const KIND_ORDER = {
  host: 0,
  server_reflexive: 1,
  relay: 2,
};

const KIND_LABEL = {
  host: 'host',
  server_reflexive: 'server-reflexive',
  relay: 'relay',
};

/**
 * Flatten, filter and order the WebTransport candidates in a session offer.
 *
 * - candidates come from `offer.candidates` and each `transport.candidates`;
 * - only QUIC/WebTransport candidates with a secure descriptor and an
 *   `https://` endpoint survive;
 * - TURN allocation candidates (`mode: "relay"`, a `relay` object, or a
 *   non-HTTPS endpoint) are dropped: a browser cannot allocate or use TURN;
 * - expired candidates are dropped (`expires_at` is Unix milliseconds, 0 means
 *   no expiry);
 * - host paths sort before server-reflexive before relay, then by descending
 *   priority, then by endpoint for a deterministic order;
 * - duplicate endpoints collapse to the first (best) entry.
 *
 * @param {object|null} offer Parsed session offer JSON.
 * @param {number|Date} [now] Current time; defaults to `Date.now()`.
 * @returns {Array<{
 *   mode: string,
 *   endpoint: string,
 *   secure: true,
 *   alpn: string|null,
 *   certificate_fingerprint: string|null,
 *   channels: object[],
 *   label: string,
 * }>} Descriptors ready to be placed in a cloned offer.
 */
export function selectTransportCandidates(offer, now = Date.now()) {
  if (!offer || typeof offer !== 'object') return [];
  const nowMs = toMillis(now);
  const transports = Array.isArray(offer.transports) ? offer.transports : [];
  const base = transports.find(
    (descriptor) => isWebTransportDescriptor(descriptor) && descriptor.secure === true,
  ) ?? {
    mode: 'quic',
    secure: true,
    alpn: 'h3',
    certificate_fingerprint: null,
    channels: [],
  };
  const entries = [];

  // Session-wide candidates have no descriptor of their own, so they inherit
  // the first secure WebTransport descriptor's ALPN, pin and channel map. If
  // the offer has no such descriptor, the HTTPS endpoint is still a valid
  // WebTransport origin and the client falls back to the default channel map.
  for (const candidate of arrayOf(offer.candidates)) {
    addCandidate(entries, candidate, base, nowMs);
  }

  for (const descriptor of transports) {
    if (!isWebTransportDescriptor(descriptor) || descriptor.secure !== true) continue;
    for (const candidate of arrayOf(descriptor.candidates)) {
      addCandidate(entries, candidate, descriptor, nowMs);
    }
  }

  entries.sort((left, right) => {
    return (
      KIND_ORDER[left.kind] - KIND_ORDER[right.kind] ||
      right.priority - left.priority ||
      compareText(left.endpoint, right.endpoint)
    );
  });

  const seen = new Set();
  const selected = [];
  for (const entry of entries) {
    if (seen.has(entry.endpoint)) continue;
    seen.add(entry.endpoint);
    selected.push(entry);
  }
  return selected;
}

/**
 * Clone an offer with exactly one transport descriptor: the selected
 * candidate's endpoint and pinned certificate.
 *
 * `OzmaClient.connect` consumes the offer JSON, so the clone keeps the session
 * id, token, expiry and the original WebTransport channel map while replacing
 * the dialled endpoint.
 */
export function offerWithCandidate(offer, candidate) {
  const transports = Array.isArray(offer?.transports) ? offer.transports : [];
  const base =
    transports.find(
      (descriptor) => isWebTransportDescriptor(descriptor) && descriptor.secure === true,
    ) ?? transports.find(isWebTransportDescriptor);
  let channels = [];
  if (Array.isArray(candidate.channels)) channels = candidate.channels;
  else if (Array.isArray(base?.channels)) channels = base.channels;
  const descriptor = {
    mode: 'quic',
    endpoint: candidate.endpoint,
    secure: true,
    alpn: candidate.alpn ?? base?.alpn ?? 'h3',
    certificate_fingerprint:
      candidate.certificate_fingerprint ?? base?.certificate_fingerprint ?? null,
    channels,
  };
  return { ...offer, transports: [descriptor] };
}

function addCandidate(entries, candidate, descriptor, nowMs) {
  if (!candidate || typeof candidate !== 'object') return;
  const mode = normalizeMode(candidate.mode ?? descriptor.mode);
  if (!WEBTRANSPORT_MODES.has(mode)) return;

  // A TURN allocation cannot be driven from a W3C WebTransport connection.
  if (candidate.relay && typeof candidate.relay === 'object') return;

  const kind = candidate.kind;
  if (!Object.hasOwn(KIND_ORDER, kind)) return;

  const endpoint = typeof candidate.endpoint === 'string' ? candidate.endpoint.trim() : '';
  if (!isHttpsUrl(endpoint)) return;

  const expiresAt = Number(candidate.expires_at ?? 0);
  if (Number.isFinite(expiresAt) && expiresAt > 0 && expiresAt <= nowMs) return;

  const priorityValue = Number(candidate.priority ?? 0);
  const priority = Number.isFinite(priorityValue) ? priorityValue : 0;
  const fingerprint =
    typeof candidate.certificate_fingerprint === 'string' &&
    candidate.certificate_fingerprint
      ? candidate.certificate_fingerprint
      : descriptor.certificate_fingerprint ?? null;

  entries.push({
    kind,
    priority,
    mode: 'quic',
    endpoint,
    secure: true,
    alpn: typeof descriptor.alpn === 'string' ? descriptor.alpn : null,
    certificate_fingerprint: fingerprint,
    channels: Array.isArray(descriptor.channels) ? descriptor.channels : [],
    label: `${KIND_LABEL[kind]} ${sanitizeEndpoint(endpoint)}`,
  });
}

function isWebTransportDescriptor(descriptor) {
  return (
    descriptor !== null &&
    typeof descriptor === 'object' &&
    WEBTRANSPORT_MODES.has(normalizeMode(descriptor.mode)) &&
    typeof descriptor.endpoint === 'string' &&
    isHttpsUrl(descriptor.endpoint.trim())
  );
}

function normalizeMode(value) {
  return typeof value === 'string' ? value.trim().toLowerCase() : '';
}

function isHttpsUrl(value) {
  try {
    const url = new URL(value);
    return url.protocol === 'https:' && url.hostname.length > 0;
  } catch {
    return false;
  }
}

// Attempt labels are shown in the status line and error text. Drop URL
// credentials, query and fragment so a malformed offer cannot leak a secret.
function sanitizeEndpoint(endpoint) {
  try {
    const url = new URL(endpoint);
    url.username = '';
    url.password = '';
    url.search = '';
    url.hash = '';
    return url.toString();
  } catch {
    return endpoint;
  }
}

function toMillis(value) {
  if (value instanceof Date) return value.getTime();
  const numeric = typeof value === 'number' ? value : Number(value);
  return Number.isFinite(numeric) ? numeric : Date.now();
}

function arrayOf(value) {
  return Array.isArray(value) ? value : [];
}

function compareText(left, right) {
  if (left === right) return 0;
  return left < right ? -1 : 1;
}
