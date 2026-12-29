// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const { name, version } = JSON.parse(readFileSync(new URL('./package.json', import.meta.url)));
const archive = fileURLToPath(new URL(`./dist/${name.slice(1).replace('/', '-')}-${version}.tgz`, import.meta.url));
const core = ext => execFileSync('tar', ['-xOzf', archive, `package/core/ozma_video_wasm${ext}`],
  { maxBuffer: 16 * 1024 * 1024 });

test('packaged OVT1 receiver commits only validated frames', {
  skip: !existsSync(archive) && 'run build.sh to create the endpoint package',
}, async () => {
  const { initSync, TemporalReceiver } = await import(`data:text/javascript;base64,${core('.js').toString('base64')}`);
  initSync({ module: core('_bg.wasm') });

  // Same 33x1 native encoder case as temporal.rs: copy across the tile
  // boundary, retain the last pixel, then repeat both tiles unchanged.
  const epoch = (1n << 63n) + 3n;
  const first = Buffer.from('4f56543180000000000000030000000000000007000000000000000100000000000000020021000191c4661fc420752b9137162f87296a2a0003010000', 'hex');
  const repeat = Buffer.from('4f5654318000000000000003000000000000000700000000000000020000000000000003002100019137162f87296a2a9137162f87296a2a000000', 'hex');
  const seed = Uint8Array.from({ length: 132 }, (_, i) => i);
  const expected = seed.slice().copyWithin(0, 4);
  assert.throws(() => new TemporalReceiver(0, 1, epoch, 7n));
  const rx = new TemporalReceiver(33, 1, epoch, 7n);
  try {
    assert.throws(() => rx.apply(2n, first));
    assert.throws(() => rx.seed(0n, seed));
    rx.seed(1n, seed);
    seed.fill(0);
    assert.throws(() => rx.seed(1n, seed));
    assert.throws(() => rx.seed(2n, seed.subarray(1)));
    assert.throws(() => rx.apply(3n, first));
    assert.throws(() => rx.apply(2n, first.subarray(0, -1)));
    for (const offset of [4, 19, 27, 35, 37, 40, 48, 58]) {
      const bad = Buffer.from(first);
      bad[offset] ^= 1;
      assert.throws(() => rx.apply(2n, bad));
    }
    const output = rx.apply(2n, first);
    assert.deepEqual(output, expected);
    output.fill(0);
    assert.throws(() => rx.apply(2n, first));
    assert.deepEqual(rx.apply(3n, repeat), expected);
  } finally {
    rx.free();
  }
});
