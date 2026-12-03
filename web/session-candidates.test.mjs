// SPDX-License-Identifier: AGPL-3.0-only
//
// Pure tests for web/session-candidates.mjs. Run with:
//   node --test web/session-candidates.test.mjs

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  offerWithCandidate,
  selectTransportCandidates,
} from './session-candidates.mjs';

const NOW = 1_700_000_000_000;

function candidate(kind, endpoint, extra = {}) {
  return {
    kind,
    mode: 'quic',
    endpoint,
    priority: 0,
    expires_at: 0,
    ...extra,
  };
}

function webtransport(candidates, extra = {}) {
  return {
    mode: 'quic',
    endpoint: 'https://node.example:4433/session',
    secure: true,
    alpn: 'h3',
    certificate_fingerprint: 'sha256:node',
    channels: [{ id: 0, kind: 'control', priority: 'realtime', reliable: true }],
    ...extra,
    candidates,
  };
}

function offer(transports, candidates = []) {
  return {
    session_id: 'session-1',
    token: 'secret-token',
    expires_at: NOW + 60_000,
    transports,
    candidates,
  };
}

test('orders host before server-reflexive before relay, then by priority', () => {
  const selected = selectTransportCandidates(
    offer([
      webtransport([
        candidate('relay', 'https://relay.example:4433/session', { priority: 1000 }),
        candidate('server_reflexive', 'https://198.51.100.10:4433/session', { priority: 10 }),
        candidate('host', 'https://192.0.2.10:4433/session', { priority: 1 }),
        candidate('host', 'https://192.0.2.11:4433/session', { priority: 100 }),
      ]),
    ]),
    NOW,
  );

  assert.deepEqual(
    selected.map((entry) => entry.label),
    [
      'host https://192.0.2.11:4433/session',
      'host https://192.0.2.10:4433/session',
      'server-reflexive https://198.51.100.10:4433/session',
      'relay https://relay.example:4433/session',
    ],
  );
  assert.equal(selected[0].mode, 'quic');
  assert.equal(selected[0].secure, true);
  assert.equal(selected[0].alpn, 'h3');
  assert.equal(selected[0].certificate_fingerprint, 'sha256:node');
  assert.equal(selected[0].channels[0].kind, 'control');
});

test('drops expired candidates but keeps no-expiry entries', () => {
  const selected = selectTransportCandidates(
    offer([
      webtransport([
        candidate('host', 'https://192.0.2.1:4433/session', { expires_at: NOW - 1 }),
        candidate('host', 'https://192.0.2.2:4433/session', { expires_at: NOW }),
        candidate('host', 'https://192.0.2.3:4433/session', { expires_at: NOW + 1 }),
        candidate('host', 'https://192.0.2.4:4433/session'),
      ]),
    ]),
    NOW,
  );

  assert.deepEqual(
    selected.map((entry) => entry.endpoint),
    ['https://192.0.2.3:4433/session', 'https://192.0.2.4:4433/session'],
  );
});

test('deduplicates across offer-wide and descriptor candidates', () => {
  const shared = 'https://192.0.2.10:4433/session';
  const selected = selectTransportCandidates(
    offer(
      [
        webtransport([
          candidate('host', shared, { priority: 5 }),
          candidate('host', 'https://192.0.2.11:4433/session', { priority: 1 }),
        ]),
      ],
      [candidate('host', shared, { priority: 100 })],
    ),
    NOW,
  );

  assert.equal(selected.length, 2);
  assert.equal(selected[0].endpoint, shared);
  assert.deepEqual(
    selected.map((entry) => entry.endpoint),
    [shared, 'https://192.0.2.11:4433/session'],
  );
});

test('malformed and empty offers select nothing', () => {
  assert.deepEqual(selectTransportCandidates(null, NOW), []);
  assert.deepEqual(selectTransportCandidates(undefined, NOW), []);
  assert.deepEqual(selectTransportCandidates({}, NOW), []);
  assert.deepEqual(selectTransportCandidates({ transports: [] }, NOW), []);
  assert.deepEqual(
    selectTransportCandidates(
      {
        transports: [
          {
            mode: 'quic',
            endpoint: 'https://node.example/session',
            secure: true,
            candidates: [
              null,
              'not-an-object',
              {},
              { kind: 'host' },
              candidate('host', 'http://node.example/session'),
              candidate('host', 'https://node.example/session', { mode: 'udp' }),
            ],
          },
        ],
      },
      NOW,
    ),
    [],
  );
  assert.deepEqual(
    selectTransportCandidates(
      offer([webtransport([candidate('host', 'https://192.0.2.1/s')], { secure: false })]),
      NOW,
    ),
    [],
  );
  assert.deepEqual(
    selectTransportCandidates(
      offer([
        {
          mode: 'quic',
          endpoint: '192.0.2.10:4433',
          secure: false,
          candidates: [candidate('host', 'https://192.0.2.10:4433/s')],
        },
      ]),
      NOW,
    ),
    [],
  );
});

test('filters TURN relay candidates but keeps an HTTPS relay origin', () => {
  const selected = selectTransportCandidates(
    offer([
      webtransport([
        candidate('relay', 'turn://relay.example:3478', {
          mode: 'relay',
          relay: { server: 'relay.example:3478', credential: 'turn-secret' },
        }),
        candidate('relay', 'https://relay.example:3478/session', {
          relay: { server: 'relay.example:3478', credential: 'turn-secret' },
        }),
        candidate('relay', 'https://relay.example:4433/session', { priority: 9 }),
        candidate('host', 'https://192.0.2.10:4433/session'),
      ]),
    ]),
    NOW,
  );

  assert.deepEqual(
    selected.map((entry) => entry.endpoint),
    ['https://192.0.2.10:4433/session', 'https://relay.example:4433/session'],
  );
  assert.ok(!JSON.stringify(selected).includes('turn-secret'));
});

test('attempt labels and cloned offers do not expose URL credentials', () => {
  const selected = selectTransportCandidates(
    offer([
      webtransport([
        candidate('host', 'https://user:password@192.0.2.10:4433/session?token=secret#frag'),
      ]),
    ]),
    NOW,
  );

  assert.equal(selected.length, 1);
  assert.ok(!selected[0].label.includes('password'));
  assert.ok(!selected[0].label.includes('secret'));
  assert.ok(!selected[0].label.includes('user'));

  const cloned = offerWithCandidate(offer([webtransport([])]), selected[0]);
  assert.equal(cloned.transports.length, 1);
  assert.equal(cloned.transports[0].endpoint, selected[0].endpoint);
  assert.equal(cloned.transports[0].certificate_fingerprint, 'sha256:node');
  assert.equal(cloned.transports[0].alpn, 'h3');
  assert.equal(cloned.transports[0].channels[0].kind, 'control');
  assert.equal(cloned.token, 'secret-token');
});

test('selects offer-wide HTTPS candidates without a transport descriptor', () => {
  const selected = selectTransportCandidates(
    {
      session_id: 'session-1',
      token: 'secret-token',
      transports: [],
      candidates: [candidate('server_reflexive', 'https://198.51.100.10:4433/session')],
    },
    NOW,
  );

  assert.equal(selected.length, 1);
  assert.equal(selected[0].alpn, 'h3');
  assert.deepEqual(selected[0].channels, []);
  const cloned = offerWithCandidate({ session_id: 'session-1', transports: [] }, selected[0]);
  assert.equal(cloned.transports[0].endpoint, 'https://198.51.100.10:4433/session');
});

test('candidate fingerprints override the descriptor pin', () => {
  const selected = selectTransportCandidates(
    offer([
      webtransport([
        candidate('host', 'https://192.0.2.10:4433/session', {
          certificate_fingerprint: 'sha256:candidate',
          priority: 2,
        }),
        candidate('server_reflexive', 'https://198.51.100.10:4433/session', { priority: 1 }),
      ]),
    ]),
    NOW,
  );

  assert.equal(selected[0].certificate_fingerprint, 'sha256:candidate');
  assert.equal(selected[1].certificate_fingerprint, 'sha256:node');
});
