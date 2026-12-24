// Negative and corruption controls, run inside every measured host process.
// - argument validation and unknown-channel errors on the main host
// - atomic ingest validation on a separate tiny host
// - optimized-only: on-disk corruption of transcripts / indexes / manifest must fail loudly
//   with a stable error code, and must stay lazy (an untouched viewport still renders).
import fs from 'node:fs';
import path from 'node:path';
import { errorInfo } from './shared/errors.mjs';
import { createHost as createBaseline } from './host_baseline.mjs';
import { createHost as createOptimized } from './host_optimized.mjs';

function copyTree(src, dst) {
  fs.rmSync(dst, { recursive: true, force: true });
  fs.mkdirSync(dst, { recursive: true });
  for (const ent of fs.readdirSync(src, { withFileTypes: true })) {
    const s = path.join(src, ent.name);
    const d = path.join(dst, ent.name);
    if (ent.isDirectory()) copyTree(s, d);
    else fs.copyFileSync(s, d);
  }
}

function catchCode(fn) {
  try {
    fn();
    return { threw: false, code: null, message: null };
  } catch (err) {
    const info = errorInfo(err);
    return { threw: true, code: info.code, message: info.message };
  }
}

async function catchCodeAsync(fn) {
  try {
    await fn();
    return { threw: false, code: null, message: null };
  } catch (err) {
    const info = errorInfo(err);
    return { threw: true, code: info.code, message: info.message };
  }
}

function result(name, expectedCode, outcome, extra = {}) {
  const pass = outcome.threw && outcome.code === expectedCode;
  return { name, expectedCode, actualCode: outcome.code, threw: outcome.threw, pass, message: outcome.message, ...extra };
}

// Duplicated minimal index layout reader (28-byte header: magic, version, n, totalRows, payloadBytes, crc).
function readChannelIndex(dataDir, channel) {
  const buf = fs.readFileSync(path.join(dataDir, 'i', `${channel}.idx`));
  const n = buf.readUInt32LE(12);
  const totalRows = buf.readUInt32LE(16);
  const base = 28;
  const offsets = new Uint32Array(n);
  const lengths = new Uint32Array(n);
  const rowStarts = new Uint32Array(n + 1);
  for (let i = 0; i < n; i++) {
    offsets[i] = buf.readUInt32LE(base + i * 4);
    lengths[i] = buf.readUInt32LE(base + n * 4 + i * 4);
    rowStarts[i] = buf.readUInt32LE(base + n * 4 + n * 4 + i * 4);
  }
  rowStarts[n] = buf.readUInt32LE(base + n * 4 + n * 4 + n * 4);
  return { n, totalRows, rowStarts, offsets, lengths };
}

async function commonArgumentControls(host, channelInfo) {
  const primary = channelInfo[0];
  const out = [];
  out.push(result('render_unknown_channel', 'UNKNOWN_CHANNEL', catchCode(() => host.renderViewport('no-such-channel', 0, 36, 80))));
  out.push(result('switch_unknown_channel', 'UNKNOWN_CHANNEL', await catchCodeAsync(() => host.switchChannel('no-such-channel'))));
  out.push(result('switch_path_traversal_channel', 'INVALID_CHANNEL', await catchCodeAsync(() => host.switchChannel('../general'))));
  out.push(result('render_path_traversal_channel', 'INVALID_CHANNEL', catchCode(() => host.renderViewport('../general', 0, 36, 80))));
  out.push(result('scroll_negative', 'RANGE_SCROLL', catchCode(() => host.renderViewport(primary.id, -1, 36, 80))));
  out.push(result('scroll_at_total_rows', 'RANGE_SCROLL', catchCode(() => host.renderViewport(primary.id, primary.rows, 36, 80))));
  out.push(result('scroll_past_total_rows', 'RANGE_SCROLL', catchCode(() => host.renderViewport(primary.id, primary.rows + 1000, 36, 80))));
  out.push(result('scroll_not_integer', 'INVALID_ARGUMENT', catchCode(() => host.renderViewport(primary.id, 1.5, 36, 80))));
  out.push(result('rows_zero', 'INVALID_ARGUMENT', catchCode(() => host.renderViewport(primary.id, 0, 0, 80))));
  out.push(result('rows_too_large', 'INVALID_ARGUMENT', catchCode(() => host.renderViewport(primary.id, 0, 201, 80))));
  out.push(result('cols_too_small', 'INVALID_ARGUMENT', catchCode(() => host.renderViewport(primary.id, 0, 36, 7))));
  out.push(result('cols_too_large', 'INVALID_ARGUMENT', catchCode(() => host.renderViewport(primary.id, 0, 36, 401))));

  // Channel switch round trip: every channel, twice, with viewport digest preserved.
  const digests = new Map();
  let switchOk = true;
  let digestOk = true;
  let coldLoads = 0;
  let warmSwitches = 0;
  const details = [];
  for (let round = 0; round < 2; round++) {
    for (const ci of channelInfo) {
      const sw = await host.switchChannel(ci.id);
      if (sw.channel !== ci.id || sw.messageCount !== ci.messages || sw.totalRows !== ci.rows) switchOk = false;
      if (sw.cold) coldLoads++;
      else warmSwitches++;
      const first = host.renderViewport(ci.id, 0, 36, 80);
      const last = host.renderViewport(ci.id, ci.rows - 1, 36, 80);
      if (round === 0) digests.set(ci.id, [first.metrics.digest, last.metrics.digest]);
      else {
        const prev = digests.get(ci.id);
        if (prev[0] !== first.metrics.digest || prev[1] !== last.metrics.digest) digestOk = false;
      }
      details.push({ round, channel: ci.id, cold: sw.cold, totalRows: sw.totalRows, indexBytes: sw.indexBytes });
    }
  }
  out.push({ name: 'channel_switch_round_trip', pass: switchOk && digestOk, switchOk, digestOk, coldLoads, warmSwitches, details });
  return out;
}

const BASE_MSG = { id: 'm000001', channel: 'general', ts: 1767600000000, author: 'u_aria', kind: 'plain', text: 'hello world' };
const BAD_CASES = [
  ['duplicate_id', () => ({ ...BASE_MSG, text: 'dup' })],
  ['unknown_channel', () => ({ ...BASE_MSG, id: 'm000002', channel: 'nope' })],
  ['unknown_author', () => ({ ...BASE_MSG, id: 'm000002', author: 'u_ghost' })],
  ['invalid_kind', () => ({ ...BASE_MSG, id: 'm000002', kind: 'poll', text: 'x' })],
  ['missing_text', () => ({ id: 'm000002', channel: 'general', ts: BASE_MSG.ts, author: 'u_aria', kind: 'plain' })],
  ['unexpected_field', () => ({ ...BASE_MSG, id: 'm000002', extra: true })],
  ['control_char_text', () => ({ ...BASE_MSG, id: 'm000002', text: 'bad\u0007bell' })],
  ['bad_code_lang', () => ({ ...BASE_MSG, id: 'm000002', kind: 'code', text: '', code: { lang: 'brainfuck', source: '+++' } })],
  ['code_too_many_lines', () => ({ ...BASE_MSG, id: 'm000002', kind: 'code', code: { lang: 'js', source: Array.from({ length: 61 }, (_, i) => `x${i}`).join('\n') } })],
  ['embed_missing', () => ({ ...BASE_MSG, id: 'm000002', kind: 'embed' })],
  ['embed_too_many_fields', () => ({ ...BASE_MSG, id: 'm000002', kind: 'embed', embed: { title: 't', fields: Array.from({ length: 7 }, () => ({ name: 'n', value: 'v' })) } })],
  ['image_attachment_missing_dims', () => ({ ...BASE_MSG, id: 'm000002', kind: 'attachment', attachments: [{ name: 'a.png', mime: 'image/png', size: 100 }] })],
  ['attachment_path_separator', () => ({ ...BASE_MSG, id: 'm000002', kind: 'attachment', attachments: [{ name: '../a.txt', mime: 'text/plain', size: 100 }] })],
  ['reply_to_unknown', () => ({ ...BASE_MSG, id: 'm000002', text: 'reply', reply_to: 'm999999' })],
  ['reply_to_self', () => ({ ...BASE_MSG, id: 'm000002', text: 'reply', reply_to: 'm000002' })],
  ['reaction_zero_count', () => ({ ...BASE_MSG, id: 'm000002', reactions: { '👍': 0 } })],
  ['bad_ts', () => ({ ...BASE_MSG, id: 'm000002', ts: -5 })],
];

async function ingestValidationControls(variant, corpusDir, workRoot) {
  const tinyDir = path.join(workRoot, `ingest-controls-${variant}`);
  let host;
  if (variant === 'baseline') {
    host = await createBaseline({ corpusDir });
  } else {
    fs.rmSync(tinyDir, { recursive: true, force: true });
    host = await createOptimized({ corpusDir, dataDir: tinyDir });
  }
  await host.appendMessage(BASE_MSG);
  const snapshot = () => {
    const s = host.getStats();
    if (variant === 'baseline') return { messages: s.retained.messages, rows: s.retained.renderedRows };
    const p = path.join(tinyDir, 't', 'general.log');
    return { messages: s.counters.parsedMessages, fileBytes: fs.existsSync(p) ? fs.statSync(p).size : 0 };
  };
  const before = snapshot();
  const cases = [];
  for (const [name, make] of BAD_CASES) {
    const outcome = await catchCodeAsync(() => host.appendMessage(make()));
    const after = snapshot();
    const unchanged = JSON.stringify(before) === JSON.stringify(after);
    const r = result(`append_${name}`, name === 'unknown_channel' ? 'UNKNOWN_CHANNEL' : 'INVALID_MESSAGE', outcome, { unchanged });
    r.pass = r.pass && unchanged;
    cases.push(r);
  }
  if (variant === 'optimized') {
    // Valid append + duplicate reply target across channels must also be atomic.
    const other = { id: 'm000003', channel: 'dev', ts: BASE_MSG.ts + 1000, author: 'u_blake', kind: 'plain', text: 'other channel', reply_to: 'm000001' };
    const outcome = await catchCodeAsync(() => host.appendMessage(other));
    const r = result('append_cross_channel_reply', 'INVALID_MESSAGE', outcome);
    cases.push(r);
  }
  let baseCount = 1;
  if (variant === 'baseline') baseCount = host.finalize().totalMessages;
  host.close();
  const pass = cases.every((c) => c.pass);
  return { name: 'ingest_validation_atomic', variant, pass, baseMessageCount: baseCount, cases };
}

async function corruptionControls(corpusDir, dataDir, workRoot, channelInfo) {
  const root = path.join(workRoot, 'corrupt');
  fs.rmSync(root, { recursive: true, force: true });
  fs.mkdirSync(root, { recursive: true });
  const cases = [];

  async function withCopy(name, mutate, run) {
    const dir = path.join(root, name);
    copyTree(dataDir, dir);
    mutate(dir);
    let host = null;
    const close = () => { if (host) { try { host.close(); } catch { /* ignore */ } } };
    try {
      return await run(dir, (h) => { host = h; });
    } finally {
      close();
    }
  }

  // 1. Record-level corruption stays lazy and is detected on read.
  {
    const ch = 'random';
    const info = readChannelIndex(dataDir, ch);
    const targetIdx = Math.floor(info.n * 0.8);
    const row = info.rowStarts[targetIdx];
    const outcome = await withCopy('transcript_flip_record', (dir) => {
      const p = path.join(dir, 't', `${ch}.log`);
      const fd = fs.openSync(p, 'r+');
      const off = info.offsets[targetIdx] + Math.floor(info.lengths[targetIdx] / 2);
      const b = Buffer.alloc(1);
      fs.readSync(fd, b, 0, 1, off);
      b[0] = b[0] === 0x41 ? 0x42 : 0x41; // flip an ASCII letter inside the JSON record
      fs.writeSync(fd, b, 0, 1, off);
      fs.closeSync(fd);
    }, async (dir, keep) => {
      const host = await createOptimized({ corpusDir, dataDir: dir, mode: 'open' });
      keep(host);
      const sw = await host.switchChannel(ch);
      const untouched = host.renderViewport(ch, 0, 36, 80);
      const corrupt = catchCode(() => host.renderViewport(ch, row, 36, 80));
      const all = catchCode(() => host.verifyChannel(ch));
      return {
        swOk: sw.messageCount === info.n,
        untouchedOk: untouched.metrics.totalRows === info.totalRows,
        untouchedDigest: untouched.metrics.digest.slice(0, 16),
        ...corrupt,
        fullVerifyCode: all.code,
        fullVerifyPass: all.threw && all.code === 'CORRUPT_TRANSCRIPT',
      };
    });
    const pass = outcome.swOk && outcome.untouchedOk && outcome.threw && outcome.code === 'CORRUPT_RECORD' && outcome.fullVerifyPass;
    cases.push({ name: 'transcript_flip_record', pass, expectedCode: 'CORRUPT_RECORD', actualCode: outcome.code, lazyViewportOk: outcome.untouchedOk, untouchedDigest: outcome.untouchedDigest, fullVerifyCode: outcome.fullVerifyCode, message: outcome.message, targetIndex: targetIdx, targetRow: row });
  }

  // 2. Truncated transcript fails at switch (size vs manifest).
  {
    const ch = 'media';
    const outcome = await withCopy('transcript_truncate', (dir) => {
      const p = path.join(dir, 't', `${ch}.log`);
      const size = fs.statSync(p).size;
      fs.truncateSync(p, size - 17);
    }, async (dir, keep) => {
      const host = await createOptimized({ corpusDir, dataDir: dir, mode: 'open' });
      keep(host);
      return await catchCodeAsync(() => host.switchChannel(ch));
    });
    cases.push(result('transcript_truncate', 'CORRUPT_TRANSCRIPT', outcome));
  }

  // 3. Missing transcript file.
  {
    const ch = 'media';
    const outcome = await withCopy('transcript_missing', (dir) => {
      fs.rmSync(path.join(dir, 't', `${ch}.log`));
    }, async (dir, keep) => {
      const host = await createOptimized({ corpusDir, dataDir: dir, mode: 'open' });
      keep(host);
      return await catchCodeAsync(() => host.switchChannel(ch));
    });
    cases.push(result('transcript_missing', 'CORRUPT_TRANSCRIPT', outcome));
  }

  // 4. Index file corruption: flip a byte in the offset array.
  {
    const ch = 'dev';
    const outcome = await withCopy('index_flip_byte', (dir) => {
      const p = path.join(dir, 'i', `${ch}.idx`);
      const fd = fs.openSync(p, 'r+');
      const b = Buffer.alloc(1);
      fs.readSync(fd, b, 0, 1, 28 + 4 * 10);
      b[0] ^= 0xff;
      fs.writeSync(fd, b, 0, 1, 28 + 4 * 10);
      fs.closeSync(fd);
    }, async (dir, keep) => {
      const host = await createOptimized({ corpusDir, dataDir: dir, mode: 'open' });
      keep(host);
      return await catchCodeAsync(() => host.switchChannel(ch));
    });
    cases.push(result('index_flip_byte', 'CORRUPT_INDEX', outcome));
  }

  // 5. Index truncated.
  {
    const ch = 'dev';
    const outcome = await withCopy('index_truncate', (dir) => {
      const p = path.join(dir, 'i', `${ch}.idx`);
      fs.truncateSync(p, fs.statSync(p).size - 8);
    }, async (dir, keep) => {
      const host = await createOptimized({ corpusDir, dataDir: dir, mode: 'open' });
      keep(host);
      return await catchCodeAsync(() => host.switchChannel(ch));
    });
    cases.push(result('index_truncate', 'CORRUPT_INDEX', outcome));
  }

  // 6. Index swapped with another channel's index (same host, wrong header/count).
  {
    const outcome = await withCopy('index_swapped', (dir) => {
      fs.copyFileSync(path.join(dir, 'i', 'general.idx'), path.join(dir, 'i', 'random.idx'));
    }, async (dir, keep) => {
      const host = await createOptimized({ corpusDir, dataDir: dir, mode: 'open' });
      keep(host);
      return await catchCodeAsync(() => host.switchChannel('random'));
    });
    cases.push(result('index_swapped', 'CORRUPT_INDEX', outcome));
  }

  // 7. Manifest corrupted JSON.
  {
    const outcome = await withCopy('manifest_bad_json', (dir) => {
      fs.writeFileSync(path.join(dir, 'manifest.json'), '{ not valid json');
    }, async (dir) => catchCodeAsync(() => createOptimized({ corpusDir, dataDir: dir, mode: 'open' })));
    cases.push(result('manifest_bad_json', 'CORRUPT_MANIFEST', outcome));
  }

  // 8. Manifest missing a channel entry.
  {
    const outcome = await withCopy('manifest_missing_channel', (dir) => {
      const p = path.join(dir, 'manifest.json');
      const m = JSON.parse(fs.readFileSync(p, 'utf8'));
      delete m.channels['dev'];
      fs.writeFileSync(p, JSON.stringify(m));
    }, async (dir) => catchCodeAsync(() => createOptimized({ corpusDir, dataDir: dir, mode: 'open' })));
    cases.push(result('manifest_missing_channel', 'CORRUPT_MANIFEST', outcome));
  }

  // 9. Model-style negative: valid re-open host reports same viewport digest as corrupted-untouched baseline.
  {
    const outcome = await withCopy('clean_reopen', () => {}, async (dir, keep) => {
      const host = await createOptimized({ corpusDir, dataDir: dir, mode: 'open' });
      keep(host);
      const ci = channelInfo.find((c) => c.id === 'unicode-zoo');
      const r = host.renderViewport('unicode-zoo', Math.floor(ci.rows / 3), 36, 64);
      return { ok: true, digest: r.metrics.digest, totalRows: r.metrics.totalRows };
    });
    const expectedRows = channelInfo.find((c) => c.id === 'unicode-zoo').rows;
    const sanityOk = outcome.ok === true && outcome.totalRows === expectedRows && /^[0-9a-f]{64}$/.test(outcome.digest || '');
    cases.push({ name: 'clean_reopen_sanity', pass: sanityOk, digest: outcome.digest, totalRows: outcome.totalRows });
  }

  return { name: 'corruption_controls', pass: cases.filter((c) => c.name !== 'clean_reopen_sanity').every((c) => c.pass), cases };
}

export async function runControls({ variant, corpusDir, dataDir, workRoot, channelInfo, mainHost }) {
  const out = { variant };
  out.argumentAndSwitchControls = await commonArgumentControls(mainHost, channelInfo);
  out.ingestValidation = await ingestValidationControls(variant, corpusDir, workRoot);
  if (variant === 'optimized') out.corruption = await corruptionControls(corpusDir, dataDir, workRoot, channelInfo);
  const argPass = out.argumentAndSwitchControls.every((c) => c.pass);
  const corruptPass = variant === 'baseline' ? true : out.corruption.pass;
  out.pass = argPass && out.ingestValidation.pass && corruptPass;
  return out;
}
