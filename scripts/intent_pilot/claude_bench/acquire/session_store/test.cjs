'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const ROOT = __dirname;
const store = require('./index.cjs');

function findBuilder() {
  const candidates = [
    process.env.SESSION_STORE_BUILDER,
    path.join(ROOT, 'target', 'release', 'session-store-build'),
    path.join(ROOT, 'target', 'debug', 'session-store-build'),
  ].filter(Boolean);
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) return candidate;
  }
  throw new Error('session-store-build binary not found; run ./build.sh');
}

function sha256Hex(data) {
  return crypto.createHash('sha256').update(data).digest('hex');
}

function expectThrow(fn, pattern, label) {
  let threw = false;
  let message = '';
  try {
    fn();
  } catch (error) {
    threw = true;
    message = String(error && error.message ? error.message : error);
  }
  assert.equal(threw, true, `${label}: expected an exception`);
  if (pattern) {
    assert.match(message, pattern, `${label}: unexpected message ${message}`);
  }
  return message;
}

function fileHeader() {
  const header = Buffer.alloc(64);
  header.write('OZSTORE1', 0, 'ascii');
  header.writeUInt32LE(1, 8);
  header.writeUInt32LE(64, 12);
  crypto.createHash('sha256').update(header.subarray(0, 32)).digest().copy(header, 32);
  return header;
}

function frame(seq, offset, payload) {
  const header = Buffer.alloc(64);
  header.write('REC1', 0, 'ascii');
  header.writeBigUInt64LE(BigInt(seq), 8);
  header.writeBigUInt64LE(BigInt(offset + 64), 16);
  header.writeUInt32LE(payload.length, 24);
  crypto.createHash('sha256').update(payload).digest().copy(header, 32);
  return Buffer.concat([header, payload]);
}

function statsOf(handle) {
  const value = store.stats(handle);
  assert.equal(typeof value, 'string', 'stats must return a JSON string');
  return JSON.parse(value);
}

function metaOf(handle, index) {
  const value = store.meta(handle, index);
  assert.equal(typeof value, 'string', 'meta must return a JSON string');
  return JSON.parse(value);
}

function main() {
  const base = fs.existsSync('/tmp/opencode') ? '/tmp/opencode' : os.tmpdir();
  const temp = fs.mkdtempSync(path.join(base, 'session-store-test-'));
  const checks = [];
  const check = (name, fn) => {
    fn();
    checks.push(name);
  };

  try {
    const addon = store;

    check('api_surface', () => {
      for (const name of ['open', 'append', 'count', 'read', 'meta', 'stats', 'close']) {
        assert.equal(typeof addon[name], 'function', `missing export ${name}`);
      }
    });

    check('append_read_meta_stats', () => {
      const transcript = path.join(temp, 'basic.transcript');
      const handle = addon.open(transcript);
      assert.equal(Number.isInteger(handle), true);
      assert.equal(handle > 0, true);
      assert.deepEqual(statsOf(handle), {
        bytes: 64,
        records: 0,
        generation: 1,
        integrity: 'ok',
      });
      const checkpoint = transcript + '.checkpoint';
      assert.equal(fs.statSync(checkpoint).size, 80);

      const messages = ['hello', 'héllo 世界\nsecond line', ''];
      messages.forEach((text, index) => {
        assert.equal(addon.append(handle, text), index);
      });
      assert.equal(addon.count(handle), 3);
      messages.forEach((text, index) => {
        assert.equal(addon.read(handle, index), text);
      });

      let expectedOffset = 64 + 64;
      messages.forEach((text, index) => {
        const bytes = Buffer.from(text, 'utf8');
        const meta = metaOf(handle, index);
        assert.deepEqual(Object.keys(meta), ['seq', 'offset', 'length', 'sha256']);
        assert.equal(meta.seq, index);
        assert.equal(meta.offset, expectedOffset);
        assert.equal(meta.length, bytes.length);
        assert.equal(meta.sha256, sha256Hex(bytes));
        expectedOffset += 64 + bytes.length;
      });

      const stats = statsOf(handle);
      assert.equal(stats.bytes, fs.statSync(transcript).size);
      assert.equal(stats.records, 3);
      assert.equal(stats.generation, 4);
      assert.equal(stats.integrity, 'ok');
      assert.equal(addon.close(handle), undefined);
      expectThrow(() => addon.count(handle), /unknown handle/, 'closed handle');
      expectThrow(() => addon.close(handle), /unknown handle/, 'double close');

      const reopened = addon.open(transcript);
      assert.deepEqual(statsOf(reopened), stats);
      messages.forEach((text, index) => {
        assert.equal(addon.read(reopened, index), text);
      });
      addon.close(reopened);
    });

    check('out_of_range_and_bad_args', () => {
      const transcript = path.join(temp, 'range.transcript');
      const handle = addon.open(transcript);
      expectThrow(() => addon.read(handle, 0), /out of range/, 'read empty');
      expectThrow(() => addon.meta(handle, 0), /out of range/, 'meta empty');
      expectThrow(() => addon.read(handle, -1), /nonnegative/, 'negative index');
      expectThrow(() => addon.read(handle, 0.5), /safe integer/, 'fractional index');
      addon.append(handle, 'one');
      expectThrow(() => addon.read(handle, 1), /out of range/, 'read past end');
      expectThrow(() => addon.meta(handle, 1), /out of range/, 'meta past end');
      expectThrow(() => addon.append(handle, 42), /string/, 'non-string append');
      expectThrow(() => addon.count('not-a-handle'), /numeric/, 'non-numeric handle');
      expectThrow(() => addon.read(999999, 0), /unknown handle/, 'unknown handle');
      addon.close(handle);
    });

    check('malformed_headers', () => {
      const empty = path.join(temp, 'empty.transcript');
      fs.writeFileSync(empty, Buffer.alloc(0));
      expectThrow(() => addon.open(empty), /header/, 'empty file');

      const short = path.join(temp, 'short.transcript');
      fs.writeFileSync(short, Buffer.from('OZSTORE1'));
      expectThrow(() => addon.open(short), /header/, 'short header');

      const valid = path.join(temp, 'valid.transcript');
      const handle = addon.open(valid);
      addon.append(handle, 'payload');
      addon.close(handle);
      const original = fs.readFileSync(valid);

      const badMagic = path.join(temp, 'magic.transcript');
      const magicBytes = Buffer.from(original);
      magicBytes[0] = 0x58;
      fs.writeFileSync(badMagic, magicBytes);
      expectThrow(() => addon.open(badMagic), /header/, 'bad magic');

      const badChecksum = path.join(temp, 'checksum.transcript');
      const checksumBytes = Buffer.from(original);
      checksumBytes[40] ^= 0xff;
      fs.writeFileSync(badChecksum, checksumBytes);
      expectThrow(() => addon.open(badChecksum), /header/, 'bad header checksum');

      const badVersion = path.join(temp, 'version.transcript');
      const versionBytes = Buffer.from(original);
      versionBytes.writeUInt32LE(9, 8);
      crypto.createHash('sha256').update(versionBytes.subarray(0, 32)).digest()
        .copy(versionBytes, 32);
      fs.writeFileSync(badVersion, versionBytes);
      expectThrow(() => addon.open(badVersion), /version/, 'bad version');
    });

    check('invalid_utf8_lazy', () => {
      const transcript = path.join(temp, 'invalid-utf8.transcript');
      const payload = Buffer.from([0x6f, 0x6b, 0x80, 0xff]);
      const header = fileHeader();
      const record = frame(0, 64, payload);
      fs.writeFileSync(transcript, Buffer.concat([header, record]));
      const handle = addon.open(transcript);
      assert.equal(addon.count(handle), 1);
      const meta = metaOf(handle, 0);
      assert.equal(meta.length, payload.length);
      assert.equal(meta.sha256, sha256Hex(payload));
      expectThrow(() => addon.read(handle, 0), /UTF-8/, 'invalid UTF-8 read');
      addon.close(handle);
      const reopened = addon.open(transcript);
      assert.equal(addon.count(reopened), 1);
      expectThrow(() => addon.read(reopened, 0), /UTF-8/, 'invalid UTF-8 read reopen');
      addon.close(reopened);
    });

    check('truncated_tail_recovery', () => {
      const transcript = path.join(temp, 'truncated.transcript');
      let handle = addon.open(transcript);
      addon.append(handle, 'first');
      addon.append(handle, 'second message');
      addon.append(handle, 'third message that gets cut');
      const before = statsOf(handle);
      addon.close(handle);
      const fullSize = fs.statSync(transcript).size;
      fs.truncateSync(transcript, fullSize - 9);

      handle = addon.open(transcript);
      const recovered = statsOf(handle);
      assert.equal(recovered.records, 2);
      assert.equal(recovered.integrity, 'recovered');
      assert.equal(recovered.generation, before.generation + 1);
      assert.equal(recovered.bytes, fs.statSync(transcript).size);
      assert.equal(recovered.bytes < fullSize, true);
      assert.equal(addon.read(handle, 0), 'first');
      assert.equal(addon.read(handle, 1), 'second message');
      expectThrow(() => addon.read(handle, 2), /out of range/, 'truncated record gone');
      addon.close(handle);

      handle = addon.open(transcript);
      const clean = statsOf(handle);
      assert.equal(clean.records, 2);
      assert.equal(clean.integrity, 'ok');
      assert.equal(clean.generation, recovered.generation);
      addon.close(handle);

      // Truncation through the next record header also recovers.
      const headerCut = path.join(temp, 'headercut.transcript');
      handle = addon.open(headerCut);
      addon.append(handle, 'keep me');
      addon.append(handle, 'drop me by cutting the record header');
      const secondMeta = metaOf(handle, 1);
      addon.close(handle);
      fs.truncateSync(headerCut, secondMeta.offset - 64 + 17);
      handle = addon.open(headerCut);
      const cutStats = statsOf(handle);
      assert.equal(cutStats.records, 1);
      assert.equal(cutStats.integrity, 'recovered');
      assert.equal(addon.read(handle, 0), 'keep me');
      addon.close(handle);
    });

    check('checkpoint_sha_validation', () => {
      const transcript = path.join(temp, 'cp-sha.transcript');
      let handle = addon.open(transcript);
      addon.append(handle, 'alpha');
      addon.append(handle, 'beta');
      addon.close(handle);
      const bytes = fs.readFileSync(transcript);
      bytes[64 + 64] ^= 0x01; // first payload byte inside the committed prefix
      fs.writeFileSync(transcript, bytes);
      expectThrow(() => addon.open(transcript), /sha256|checkpoint/, 'checkpoint sha mismatch');
    });

    check('write_after_checkpoint_and_two_handles', () => {
      const transcript = path.join(temp, 'tail.transcript');
      const checkpoint = transcript + '.checkpoint';
      let handle = addon.open(transcript);
      addon.append(handle, 'committed');
      const committedStats = statsOf(handle);
      addon.close(handle);
      const oldCheckpoint = fs.readFileSync(checkpoint);

      handle = addon.open(transcript);
      addon.append(handle, 'written after checkpoint');
      addon.close(handle);
      fs.writeFileSync(checkpoint, oldCheckpoint);

      handle = addon.open(transcript);
      const recovered = statsOf(handle);
      assert.equal(recovered.records, 2);
      assert.equal(recovered.integrity, 'recovered');
      assert.equal(recovered.generation, committedStats.generation + 1);
      assert.equal(addon.read(handle, 1), 'written after checkpoint');
      addon.close(handle);

      // Two handles hold independent read-only mappings of the same file.
      const first = addon.open(transcript);
      const second = addon.open(transcript);
      assert.equal(addon.count(first), 2);
      assert.equal(addon.count(second), 2);
      for (const index of [0, 1]) {
        assert.equal(addon.read(first, index), addon.read(second, index));
        assert.deepEqual(metaOf(first, index), metaOf(second, index));
      }
      assert.equal(addon.append(first, 'third'), 2);
      const after = statsOf(first);
      assert.equal(after.records, 3);
      assert.equal(after.bytes, fs.statSync(transcript).size);
      assert.equal(addon.read(first, 2), 'third');
      assert.equal(addon.count(second), 2);
      assert.equal(addon.read(second, 1), 'written after checkpoint');
      const third = addon.open(transcript);
      assert.deepEqual(statsOf(third), after);
      assert.equal(addon.read(third, 2), 'third');
      addon.close(first);
      addon.close(second);
      addon.close(third);
    });

    check('cli_builder_deterministic', () => {
      const builder = findBuilder();
      const input = path.join(temp, 'input.jsonl');
      const lines = [
        JSON.stringify({ role: 'user', text: 'first turn\nwith newline' }),
        '',
        JSON.stringify({ role: 'assistant', text: 'second turn — unicode ✓' }),
        JSON.stringify('bare json string line'),
        '',
      ];
      fs.writeFileSync(input, lines.join('\n'));
      const outA = path.join(temp, 'a.transcript');
      const outB = path.join(temp, 'b.transcript');
      const runA = spawnSync(builder, [input, outA], { encoding: 'utf8' });
      const runB = spawnSync(builder, [input, outB], { encoding: 'utf8' });
      assert.equal(runA.status, 0, runA.stderr);
      assert.equal(runB.status, 0, runB.stderr);
      const summaryA = JSON.parse(runA.stdout);
      const summaryB = JSON.parse(runB.stdout);
      assert.equal(summaryA.records, 3);
      assert.equal(summaryA.generation, 4);
      assert.equal(summaryA.integrity, 'ok');
      assert.equal(summaryA.bytes, fs.statSync(outA).size);
      assert.equal(summaryA.sha256, sha256Hex(fs.readFileSync(outA)));
      assert.equal(summaryA.bytes, summaryB.bytes);
      assert.equal(summaryA.sha256, summaryB.sha256);
      assert.deepEqual(fs.readFileSync(outA), fs.readFileSync(outB));
      assert.deepEqual(fs.readFileSync(outA + '.checkpoint'), fs.readFileSync(outB + '.checkpoint'));

      const handle = addon.open(outA);
      assert.equal(addon.count(handle), 3);
      assert.equal(addon.read(handle, 0), 'first turn\nwith newline');
      assert.equal(addon.read(handle, 1), 'second turn — unicode ✓');
      assert.equal(addon.read(handle, 2), 'bare json string line');
      addon.close(handle);

      const bad = path.join(temp, 'bad.jsonl');
      fs.writeFileSync(bad, '{"text":"ok"}\n{"role":"user"}\n');
      const badOut = path.join(temp, 'bad.transcript');
      const runBad = spawnSync(builder, [bad, badOut], { encoding: 'utf8' });
      assert.notEqual(runBad.status, 0);
      assert.match(runBad.stderr, /missing string field "text"/);
      assert.equal(fs.existsSync(badOut), false);
    });

    const runtime = process.versions.bun
      ? { name: 'bun', version: process.versions.bun }
      : { name: 'node', version: process.versions.node };
    process.stdout.write(JSON.stringify({
      ok: true,
      runtime,
      checks,
      check_count: checks.length,
    }) + '\n');
  } finally {
    fs.rmSync(temp, { recursive: true, force: true });
  }
}

try {
  main();
} catch (error) {
  process.stderr.write((error && error.stack ? error.stack : String(error)) + '\n');
  process.exitCode = 1;
}
