// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { nestedCompositor } from './nested.js';

function scene(canvas) {
  const source = id => ({ id, width: 2, height: 2, canView: () => true });
  const layer = (id, x = 0) => ({ id, x, y: 0 });
  return { canvas, root: 'out', sources: [source('a'), source('b')], nodes: [
    { id: 'out', width: 8, height: 4, layout: [
      { ...layer('left'), width: 4, height: 4 }, { ...layer('right', 4), width: 4, height: 4 }] },
    { id: 'left', width: 2, height: 2, layout: [layer('shared'), layer('b')] },
    { id: 'right', width: 2, height: 2, layout: [layer('shared')] },
    { id: 'shared', width: 2, height: 2, layout: [layer('a')] }
  ] };
}

function surface() {
  const ctx = { save() {}, restore() {}, beginPath() {}, rect() {}, clip() {}, clearRect() {}, drawImage() {} };
  return { width: 8, height: 4, ownerDocument: { createElement: surface }, getContext: () => ctx };
}

test('reject invalid or excessive graphs before allocating surfaces', () => {
  for (const [edit, reason] of [
    [g => g.nodes[3].layout[0].id = 'left', /cycle/],
    [g => g.nodes[3].layout[0].id = 'none', /unknown/],
    [g => g.sources[0].id = 'out', /graph id/],
    [g => g.nodes[1].layout.pop(), /unreachable/],
    [g => g.nodes[0].layout[1].x++, /placement/],
    [g => g.sources[0].width = 8193, /pixels/],
    [g => g.sources[0].canView = true, /grant/],
    [g => g.nodes[2].layout = Array(129).fill(g.nodes[2].layout[0]), /edges/],
    [g => g.nodes[3].layout = Array(64).fill(g.nodes[3].layout[0]), /expansion/],
    [g => {
      for (let i = 0; i < 6; i++) {
        const child = g.nodes.at(-1);
        g.nodes.push({ ...child, id: i });
        child.layout = [{ id: i, x: 0, y: 0 }];
      }
    }, /expansion/]
  ]) {
    const graph = scene({ width: 8, height: 4 });
    edit(graph);
    assert.throws(() => nestedCompositor(graph), reason);
  }
});

test('independent sequence spaces, exact damage through diamond, renewal and denial', () => {
  const mix = nestedCompositor(scene(surface()));
  const rendered = () => mix.lastRender().map(n => n.id);
  assert.ok(mix.push('a', 500n, {}));
  assert.deepEqual(rendered(), ['shared', 'left', 'right', 'out']);
  assert.ok(mix.push('b', 0n, {}));
  assert.deepEqual(rendered(), ['left', 'out']);
  assert.equal(mix.push('a', 500n, {}), false);
  assert.deepEqual(rendered(), []);
  const dirty = [{ x: 1, y: 0, width: 1, height: 1 }];
  assert.equal(mix.push('a', 501n, {}, 0n, Array(33).fill(dirty[0])), false);
  assert.ok(mix.push('a', 501n, {}, 0n, dirty));
  assert.deepEqual(mix.lastRender().at(-1).damage, [
    { x: 2, y: 0, width: 2, height: 2 }, { x: 6, y: 0, width: 2, height: 2 }]);
  assert.ok(mix.revoke('a'));
  assert.equal(mix.push('a', 502n, {}), false);
  let deny = false;
  const grant = { revision: 2n, canView() { if (deny) throw Error(); return true; } };
  assert.ok(mix.renew('a', grant));
  assert.equal(mix.renew('a', grant), false);
  assert.equal(mix.push('a', 503n, {}), false);
  assert.ok(mix.push('a', 0n, {}, 2n));
  deny = true;
  mix.tick();
  assert.deepEqual(rendered(), ['shared', 'left', 'right', 'out']);
  deny = false;
  assert.equal(mix.push('a', 1n, {}, 2n), false);
  mix.close();
  assert.equal(mix.push('b', 1n, {}), false);
});

// Run with OV_NESTED_BROWSER=firefox or chromium and Python Playwright installed.
async function browserChecks(nestedCompositor, scene) {
  const canvas = document.createElement('canvas');
  canvas.width = 8; canvas.height = 4;
  const ctx = canvas.getContext('2d');
  const mix = nestedCompositor(scene(canvas));
  const src = new OffscreenCanvas(2, 2), draw = src.getContext('2d');
  function paint(color) {
    draw.clearRect(0, 0, 2, 2);
    draw.fillStyle = color;
    draw.fillRect(0, 0, 2, 2);
    return src;
  }
  function pixel(x, y, expected) {
    const actual = ctx.getImageData(x, y, 1, 1).data.join();
    if (actual !== expected) throw Error(`${x},${y}: ${actual} expected ${expected}`);
  }
  const red = '255,0,0,255', blue = '0,0,255,255', clear = '0,0,0,0';
  mix.push('a', 1n, paint('red'));
  mix.push('b', 1n, paint('rgba(0,255,0,0.5)'));
  const blend = ctx.getImageData(0, 0, 1, 1).data.join();
  if (!['127,128,0,255', '128,127,0,255'].includes(blend)) throw Error(blend);
  const r = { x: 1, y: 0, width: 1, height: 1 };
  mix.push('a', 2n, paint('blue'), 0n, [r, r]);
  pixel(0, 0, blend); pixel(6, 1, blue); pixel(6, 2, red);
  pixel(2, 0, blend.startsWith('127') ? '0,128,127,255' : '0,127,128,255');
  paint('white');
  mix.revoke('b');
  pixel(0, 0, red); pixel(2, 1, blue);
  mix.renew('b', { revision: 1n, canView: () => true, expiresAt: Date.now() + 150 });
  mix.push('b', 0n, src, 1n);
  pixel(0, 0, '255,255,255,255');
  await new Promise(resolve => setTimeout(resolve, 300));
  pixel(0, 0, red); pixel(2, 1, blue);
  draw.clearRect(0, 0, 2, 2);
  mix.push('a', 3n, src, 0n, [r]);
  pixel(2, 0, clear); pixel(7, 1, clear); pixel(7, 2, red);
  mix.close();
  pixel(7, 2, clear);
}

const browser = process.env.OV_NESTED_BROWSER;
test('browser canvas clipping, snapshots, transparency, withdrawal and idle expiry', { skip: !browser }, () => {
  const source = readFileSync(new URL('./nested.js', import.meta.url), 'utf8');
  const result = spawnSync('python3', ['-c', `
import os, sys
from playwright.sync_api import sync_playwright
with sync_playwright() as p:
    browser = (p.chromium.launch(executable_path=os.getenv('OZMA_CHROMIUM'))
               if sys.argv[1] == 'chromium' else p.firefox.launch())
    browser.new_page().evaluate(sys.stdin.read())
    browser.close()
`, browser], { input: `async () => {
    const {nestedCompositor} = await import('data:text/javascript;base64,${Buffer.from(source).toString('base64')}');
    await (${browserChecks})(nestedCompositor, ${scene});
  }`, encoding: 'utf8', timeout: 30000 });
  assert.equal(result.status, 0, result.stderr || String(result.error));
});
