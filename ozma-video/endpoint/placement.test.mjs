import assert from 'node:assert/strict';
import test from 'node:test';
import { selectPlacement } from './placement.js';

const limits = { latencyMs: 20, bps: 1000, bytes: 500, exact: true };

function route(site, operations = ['decode', 'process', 'encode']) {
  return {
    id: site, site, authorized: true, operations,
    resources: { observedMs: 100, expiresMs: 200, encode: 1, decode: 1,
      encodeMs: 4, decodeMs: 2, processMs: 3 },
    networkMs: 11, bps: 1000, bytes: 500, exact: true,
  };
}

function pick(candidates, overrides = {}, nowMs = 100) {
  return selectPlacement({ nowMs, candidates, limits: { ...limits, ...overrides } });
}

test('compatible forwarding wins without codec grants or unused costs', () => {
  const origin = route('origin');
  origin.networkMs = 0;
  const relay = route('relay', []);
  relay.resources = { observedMs: 100, expiresMs: 200 };
  assert.equal(pick([origin, relay]), relay);
  relay.authorized = false;
  assert.equal(pick([relay, origin]), origin);
  relay.authorized = true;
  relay.resources.expiresMs = 100;
  assert.equal(pick([relay, origin]), origin);
});

test('switches sites as costs, grants, authorization and freshness change', () => {
  const browser = route('browser');
  const origin = route('origin');
  const relay = route('relay');
  const candidates = [relay, origin, browser];
  browser.resources.encodeMs = 1;
  origin.networkMs = 10;
  assert.equal(pick(candidates), browser);
  browser.resources.encodeMs = 4;
  assert.equal(pick(candidates), origin);
  origin.resources.decode = 0;
  assert.equal(pick(candidates), relay);
  relay.authorized = false;
  assert.equal(pick(candidates), browser);
  browser.resources.observedMs = 101;
  assert.equal(pick(candidates), null);
  assert.equal(pick(candidates, {}, 101), browser);
  assert.equal(pick(candidates, {}, 200), null);
});

test('all limits apply inclusively to forwarding and processing', () => {
  for (const operations of [[], ['decode', 'process', 'encode']]) {
    const candidate = route('browser', operations);
    if (!operations.length) candidate.networkMs = 20;
    assert.equal(pick([candidate]), candidate);
    for (const limit of [{ latencyMs: 19 }, { bps: 999 }, { bytes: 499 }]) {
      assert.equal(pick([candidate], limit), null);
    }
    candidate.exact = false;
    assert.equal(pick([candidate]), null);
    assert.equal(pick([candidate], { exact: false }), candidate);
  }
});

test('requires grants only for requested codecs and charges every operation', () => {
  const candidate = route('origin', ['encode']);
  candidate.resources.decode = false;
  candidate.resources.encode = true;
  assert.equal(pick([candidate]), candidate);
  candidate.operations.push('encode');
  assert.equal(pick([candidate]), null);
  candidate.resources.encode = 2;
  assert.equal(pick([candidate]), candidate);
  assert.equal(pick([candidate], { latencyMs: 18 }), null);
});

test('breaks latency ties by bandwidth, memory and input order', () => {
  const a = route('browser');
  const b = route('relay');
  assert.equal(pick([a, b]), a);
  b.bytes--;
  assert.equal(pick([a, b]), b);
  a.bps--;
  assert.equal(pick([a, b]), a);
});

test('missing or invalid evidence cannot make a candidate cheaper', () => {
  const a = route('origin');
  for (const fields of [{ site: 'unknown' }, { authorized: 1 }, { operations: ['other'] },
    { operations: undefined }, { networkMs: -1 }, { bps: NaN }, { bytes: Infinity }]) {
    assert.equal(pick([{ ...a, ...fields }]), null);
  }
  for (const key of Object.keys(a.resources)) {
    assert.equal(pick([{ ...a, resources: { ...a.resources, [key]: undefined } }]), null);
  }
  assert.equal(pick([a], { latencyMs: NaN }), null);
  assert.equal(pick([a], {}, NaN), null);
  assert.equal(pick([]), null);
});
