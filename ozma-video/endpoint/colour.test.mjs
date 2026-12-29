// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { colourCompositor } from './colour.js';

const srgb = { primaries: 'rec709', transfer: 'srgb', whiteNits: 100 };
const pq = { primaries: 'rec2020', transfer: 'pq' };
const linear = { primaries: 'rec709', transfer: 'linear', unitNits: 100 };
const output = { ...srgb, peakNits: 100, toneMap: 'clip' };
const pixel = { width: 1, height: 1 };
const source = (id, profile) => ({ id, ...pixel, profile, canView: () => true });
const layer = (id, opacity = 1) => ({ id, x: 0, y: 0, opacity });
const node = (id, ...layout) => ({ id, ...pixel, layout });
const frame = (r, g = r, b = r, a = 1) => Float64Array.of(r,g,b,a);
const scene = (profile = srgb) => ({ sources: [source('a', profile)], root: 'root', output,
  nodes: [node('root', layer('a'))] });
function near(actual, expected, tolerance = 1e-6) {
  assert.equal(actual.length, expected.length);
  expected.forEach((value, i) => assert.ok(Math.abs(actual[i]-value) <= tolerance,
    `${actual[i]} expected ${value} at ${i}`));
}

test('absolute D65 columns, transfer and straight alpha, including HLG luminance coupling', () => {
  for (const [profile, rgb, xyz, peakNits] of [
    [srgb, frame(1,0,0), [41.23907993,21.26390059,1.93308187], 100],
    [{ ...srgb, primaries: 'display-p3' }, frame(1,0,0), [48.65709486,22.89745641,0], 100],
    [pq, frame(0.751827096247041,0,0), [636.9580483,262.700212,0], 10000],
    [{ ...srgb, transfer: 'gamma', exponent: 2 }, frame(0.5,0,0), [10.3097699825,5.3159751475,0.4832704675], 100],
    [{ ...pq, transfer: 'hlg', peakNits: 1000, systemGamma: 1.2 }, frame(0.5,0,0),
      [0.6369580483,0.262700212,0].map(x => 1000*x/12*(0.262700212/12)**0.2), 1000]
  ]) {
    const mix = colourCompositor({ ...scene(profile), output: { ...profile, peakNits, toneMap: 'clip' } });
    rgb[3] = 0.25;
    assert.ok(mix.push('a', 0n, rgb));
    near(mix.working(), [...xyz.map(x => x/4), 0.25]);
    near(mix.read(), rgb, 3e-6);
    assert.ok(mix.push('a', 1n, frame(0.8,0.4,0.2)));
    near(mix.read(), frame(0.8,0.4,0.2));
    mix.close();
  }
});

test('shared group: signed extended linear and PQ highlights survive until root shoulder', () => {
  const mix = colourCompositor({ sources: [source('a', linear), source('b', pq)], root: 'root',
    output: { ...linear, peakNits: 100, toneMap: 'shoulder', kneeNits: 50 },
    nodes: [node('root', layer('group', 0.5), layer('group', 0.5)),
      node('group', layer('a'), layer('b'))] });
  const signed = frame(-2,2,2,0.5);
  assert.ok(mix.push('a', 0n, signed));
  signed.fill(0);
  assert.ok(mix.push('b', 0n, frame(0.751827096247041,0.751827096247041,0.751827096247041,0.5)));
  // Group premultiplied RGB = [450,550,550], alpha .75. Two half-opacity copies.
  const alpha = 0.375 * (1+0.625), y = (550 - 100*0.2126390059)/0.75;
  near(mix.working(), [(550*0.9504559271-100*0.4123907993)/0.75*alpha, y*alpha,
    (550*1.0890577507-100*0.0193308187)/0.75*alpha, alpha]);
  const factor = (50 + 50*(y-50)/y)/y/100/0.75;
  // Green and blue still exceed the display peak after the luminance shoulder.
  assert.ok(550*factor > 1);
  near(mix.read(), [450*factor,1,1,alpha]);
  mix.read().fill(0); mix.working().fill(0);
  assert.ok(mix.working()[1] > 100);
  assert.ok(mix.revoke('b'));
  assert.ok(mix.working()[0] < 0.15*100);
  assert.equal(mix.read()[0], 0);
  mix.close();
});

function surface() {
  const ctx = { createImageData: () => ({ data: new Uint8ClampedArray(4) }),
    putImageData(image) { this.pixel = [...image.data]; } };
  return { ...pixel, ctx, getContext: () => ctx };
}

test('sRGB canvas blends in linear light; expiry alone redraws retained sibling', t => {
  const canvas = surface(), graph = scene();
  let now = 100;
  t.mock.method(Date, 'now', () => now);
  let timer;
  t.mock.method(globalThis, 'setTimeout', (fn, ms) => { timer = { fn, ms }; });
  graph.sources.push({ ...source('b', srgb), expiresAt: 150 });
  graph.nodes[0].layout.push(layer('b', 0.5));
  const mix = colourCompositor({ ...graph, canvas });
  assert.ok(mix.push('a', 99n, frame(0)));
  assert.ok(mix.push('b', 0n, new Uint8ClampedArray(4).fill(255)));
  assert.deepEqual(canvas.ctx.pixel, [188,188,188,255]);
  assert.equal(timer.ms, 50);
  now = 150;
  timer.fn();
  assert.deepEqual(canvas.ctx.pixel, [0,0,0,255]);
  assert.equal(mix.push('b', 1n, frame(1)), false);
  assert.ok(mix.revoke('a'));
  assert.deepEqual(canvas.ctx.pixel, [0,0,0,0]);
  mix.close();
});

test('independent grants, fail-closed reads, revision fencing and transactional rejection', () => {
  const mix = colourCompositor(scene());
  assert.ok(mix.push('a', 4n, frame(1)));
  for (const data of [frame(NaN), frame(1.1), frame(-1), frame(0,0,0,2), new Float32Array(3)])
    assert.equal(mix.push('a', 5n, data), false);
  assert.equal(mix.push('a', 4n, frame(0)), false);
  near(mix.read(), frame(1));
  assert.ok(mix.push('a', 5n, frame(0.5)));
  assert.ok(mix.revoke('a'));
  assert.equal(mix.push('a', 6n, frame(1)), false);
  let deny = false;
  const grant = { revision: 1n, canView() { if (deny) throw Error(); return true; } };
  assert.ok(mix.renew('a', grant));
  assert.equal(mix.renew('a', grant), false);
  assert.equal(mix.push('a', 7n, frame(1)), false);
  assert.ok(mix.push('a', 0n, frame(1), 1n));
  deny = true;
  near(mix.read(), [0,0,0,0]);
  deny = false;
  assert.equal(mix.push('a', 1n, frame(1), 1n), false);
  mix.close();
  assert.equal(mix.working(), null);
  assert.equal(mix.read(), null);
});

test('reject ambiguous profiles, canvas mislabelling and excessive graphs before allocation', () => {
  for (const profile of [{}, { ...srgb, transfer: 'auto' }, { ...linear, unitNits: Infinity },
    { ...pq, transfer: 'hlg', peakNits: 1000 }]) assert.throws(() => colourCompositor(scene(profile)));
  for (const patch of [{ toneMap: undefined }, { toneMap: 'shoulder', kneeNits: 100 },
    { peakNits: 101 }, { primaries: 'display-p3' }])
    assert.throws(() => colourCompositor({ ...scene(), canvas: surface(), output: { ...output, ...patch } }));
  for (const [edit, reason] of [
    [n => n.layout.push(layer('root')), /cycle/],
    [n => n.layout.push(layer('a', NaN)), /placement/],
    [n => n.layout = Array(129).fill(layer('a')), /edges/],
    [n => Object.assign(n, { width: 8192, height: 8192 }), /pixels/],
    [n => Object.assign(n, { width: 1024, height: 1024,
      layout: Array(17).fill({ ...layer('a'), width: 1024, height: 1024 }) }), /blend budget/]
  ]) {
    const graph = scene();
    edit(graph.nodes[0]);
    assert.throws(() => colourCompositor(graph), reason);
  }
});
