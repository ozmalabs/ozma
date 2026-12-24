// Host B (optimized): channel transcripts live on disk with a byte-offset + row index.
// Only the visible viewport plus bounded read-ahead are parsed; channel indexes are loaded
// lazily on switchChannel (one active channel at a time); derived content is held in
// byte-capped LRU caches with explicit hit/miss/eviction/peak accounting.
import fs from 'node:fs';
import path from 'node:path';
import { fail, HostError } from './shared/errors.mjs';
import { loadMeta } from './shared/meta.mjs';
import { clipRow } from './shared/width.mjs';
import { crc32 } from './shared/crc32.mjs';
import {
  buildBody, computeEmbedPart, computeAttachmentPart, computeReactionPart,
  bodyFromParts, countsFor, previewText, replyLineFor,
  addCounts, zeroCounts, WRAP_WIDTH, REPLY_SNIPPET_CELLS,
} from './shared/render.mjs';
import { rowCountLean } from './shared/rowheight.mjs';
import { validateMessage, validateChannelId, validateViewportArgs } from './shared/validate.mjs';
import { ByteLRU, DEFAULT_CACHE_CAPS } from './shared/lru.mjs';
import { sha256Hex, makeMetrics } from './shared/metrics.mjs';

export const FORMAT = 'ozma-discord-channel-host/1';
export const READ_AHEAD = 4;
const MAGIC = 'OZMACH01';
const MAGIC_BUF = Buffer.from(MAGIC, 'ascii');
const VERSION = 1;
const HEADER_BYTES = 8 + 5 * 4; // magic, version, messageCount, totalRows, payloadBytes, transcriptCrc32
const TRAILER_BYTES = 4;

function indexLayout(n) {
  const offsets = HEADER_BYTES;
  const lengths = offsets + n * 4;
  const rowStarts = lengths + n * 4;
  const crcs = rowStarts + (n + 1) * 4;
  const sorted = crcs + n * 4;
  const bodyLen = sorted + n * 12;
  return { offsets, lengths, rowStarts, crcs, sorted, bodyLen, totalBytes: bodyLen + TRAILER_BYTES };
}

function rowsBytes(rows) {
  let b = 48;
  for (const r of rows) b += Buffer.byteLength(r, 'utf8') + 16;
  return b;
}

function encodeId(id) {
  const b = Buffer.alloc(8);
  b.write(id, 0, 'ascii');
  return b;
}

export async function createHost(options = {}) {
  const { corpusDir } = options;
  const mode = options.mode || 'fresh';
  if (!corpusDir) fail('INVALID_ARGUMENT', 'corpusDir is required');
  if (!options.dataDir) fail('INVALID_ARGUMENT', 'dataDir is required for optimized host');
  const dataDir = path.resolve(options.dataDir);
  if (dataDir === path.parse(dataDir).root || dataDir === path.resolve(process.env.HOME || '/nonexistent')) {
    fail('INVALID_ARGUMENT', `refusing to use ${dataDir} as dataDir`);
  }
  if (mode !== 'fresh' && mode !== 'open') fail('INVALID_ARGUMENT', `unknown mode ${mode}`);
  const meta = loadMeta(corpusDir);
  const dirs = { transcripts: path.join(dataDir, 't'), indexes: path.join(dataDir, 'i') };

  const capConfig = {};
  for (const name of Object.keys(DEFAULT_CACHE_CAPS)) {
    const base = DEFAULT_CACHE_CAPS[name];
    const over = options.cacheCaps && options.cacheCaps[name] ? options.cacheCaps[name] : {};
    capConfig[name] = { maxBytes: over.maxBytes ?? base.maxBytes, maxEntries: over.maxEntries ?? base.maxEntries };
  }
  const caches = {
    messages: new ByteLRU('messages', capConfig.messages.maxBytes, capConfig.messages.maxEntries),
    tokens: new ByteLRU('tokens', capConfig.tokens.maxBytes, capConfig.tokens.maxEntries),
    rows: new ByteLRU('rows', capConfig.rows.maxBytes, capConfig.rows.maxEntries),
    embeds: new ByteLRU('embeds', capConfig.embeds.maxBytes, capConfig.embeds.maxEntries),
    replies: new ByteLRU('replies', capConfig.replies.maxBytes, capConfig.replies.maxEntries),
  };

  let ready = false;
  let manifest = null;
  let active = null; // { id, fd, n, totalRows, payloadBytes, transcriptCrc32, offsets, lengths, rowStarts, crcs, sortedBytes }
  let writers = null;
  const counters = {
    parsedMessages: 0,
    rowsComputed: 0,
    viewportCalls: 0,
    readAheadMessages: 0,
    maxMessagesParsedPerViewport: 0,
    diskReads: 0,
    diskBytesRead: 0,
    indexLoads: 0,
    channelSwitches: 0,
    replyLookups: 0,
  };

  function transcriptPath(id) { return path.join(dirs.transcripts, `${id}.log`); }
  function indexPath(id) { return path.join(dirs.indexes, `${id}.idx`); }

  function ensureWriter(channel) {
    let w = writers.get(channel);
    if (w) return w;
    const fd = fs.openSync(transcriptPath(channel), 'w');
    w = {
      fd, channel, pos: 0, totalRows: 0,
      offsets: [], lengths: [], rowStarts: [0], crcs: [], ids: [], idSet: new Set(),
    };
    writers.set(channel, w);
    return w;
  }

  if (mode === 'fresh') {
    fs.rmSync(dataDir, { recursive: true, force: true });
    fs.mkdirSync(dirs.transcripts, { recursive: true });
    fs.mkdirSync(dirs.indexes, { recursive: true });
    writers = new Map();
  } else {
    let raw;
    try {
      raw = fs.readFileSync(path.join(dataDir, 'manifest.json'), 'utf8');
    } catch (err) {
      fail('CORRUPT_MANIFEST', `cannot read host manifest: ${err.message}`);
    }
    try { manifest = JSON.parse(raw); } catch (err) { fail('CORRUPT_MANIFEST', `manifest is not valid JSON: ${err.message}`); }
    if (!manifest || manifest.format !== FORMAT || !manifest.channels || typeof manifest.channels !== 'object') {
      fail('CORRUPT_MANIFEST', 'manifest format mismatch');
    }
    for (const id of meta.channelIds) {
      const m = manifest.channels[id];
      if (!m || !Number.isInteger(m.messageCount) || !Number.isInteger(m.totalRows) || !Number.isInteger(m.payloadBytes) || !Number.isInteger(m.transcriptCrc32)) {
        fail('CORRUPT_MANIFEST', `manifest missing channel ${id}`);
      }
    }
    ready = true;
  }

  async function appendMessage(msg) {
    if (mode !== 'fresh') fail('STATE', 'open-mode host is read-only');
    if (ready) fail('STATE', 'host is finalized; cannot append');
    validateMessage(msg, meta);
    const w = ensureWriter(msg.channel);
    if (w.idSet.has(msg.id)) fail('INVALID_MESSAGE', `duplicate message id ${msg.id}`);
    if (msg.reply_to !== undefined && !w.idSet.has(msg.reply_to)) {
      fail('INVALID_MESSAGE', `reply_to ${msg.reply_to} must reference an earlier message in the same channel`);
    }
    // Transient height computation for the scroll index; derived content is discarded here
    // and recomputed lazily only when the message scrolls into the viewport.
    const rowCount = rowCountLean(msg, meta);
    const lineBuf = Buffer.from(JSON.stringify(msg), 'utf8');
    const lineCrc = crc32(lineBuf);
    const out = Buffer.allocUnsafe(lineBuf.length + 1);
    lineBuf.copy(out, 0);
    out[lineBuf.length] = 0x0a;
    let written = 0;
    while (written < out.length) {
      const k = fs.writeSync(w.fd, out, written, out.length - written, null);
      if (k <= 0) fail('IO', 'short write to transcript');
      written += k;
    }
    w.offsets.push(w.pos);
    w.lengths.push(lineBuf.length);
    w.crcs.push(lineCrc);
    w.ids.push(msg.id);
    w.idSet.add(msg.id);
    w.totalRows += rowCount;
    w.rowStarts.push(w.totalRows);
    w.pos += out.length;
  }

  function withIoError(code, message, fn) {
    try { return fn(); } catch (err) {
      if (err instanceof HostError) throw err;
      fail(code, `${message}: ${err.message}`);
    }
  }

  function finalize() {
    if (mode !== 'fresh') fail('STATE', 'open-mode host cannot finalize');
    if (ready) fail('STATE', 'host already finalized');
    const channelsOut = {};
    let totalMessages = 0;
    let totalRows = 0;
    for (const id of meta.channelIds) {
      const w = writers.get(id);
      if (!w) fail('STATE', `channel ${id} was never opened for writing`);
      fs.fsyncSync(w.fd);
      fs.closeSync(w.fd);
      w.fd = -1;
      const tPath = transcriptPath(id);
      const payload = fs.readFileSync(tPath);
      if (payload.length !== w.pos) fail('IO', `transcript size mismatch for ${id}: ${payload.length} vs ${w.pos}`);
      const transcriptCrc32 = crc32(payload);
      const n = w.ids.length;
      const lay = indexLayout(n);
      const buf = Buffer.alloc(lay.totalBytes);
      MAGIC_BUF.copy(buf, 0);
      buf.writeUInt32LE(VERSION, 8);
      buf.writeUInt32LE(n, 12);
      buf.writeUInt32LE(w.totalRows, 16);
      buf.writeUInt32LE(payload.length, 20);
      buf.writeUInt32LE(transcriptCrc32, 24);
      for (let i = 0; i < n; i++) {
        buf.writeUInt32LE(w.offsets[i], lay.offsets + i * 4);
        buf.writeUInt32LE(w.lengths[i], lay.lengths + i * 4);
        buf.writeUInt32LE(w.crcs[i], lay.crcs + i * 4);
        buf.writeUInt32LE(w.rowStarts[i], lay.rowStarts + i * 4);
      }
      buf.writeUInt32LE(w.rowStarts[n], lay.rowStarts + n * 4);
      const order = Array.from({ length: n }, (_, i) => i).sort((a, b) => (w.ids[a] < w.ids[b] ? -1 : w.ids[a] > w.ids[b] ? 1 : 0));
      for (let k = 0; k < n; k++) {
        const idx = order[k];
        const off = lay.sorted + k * 12;
        const ib = encodeId(w.ids[idx]);
        ib.copy(buf, off);
        buf.writeUInt32LE(idx, off + 8);
      }
      const idxCrc = crc32(buf, 0, lay.bodyLen);
      buf.writeUInt32LE(idxCrc, lay.bodyLen);
      fs.writeFileSync(indexPath(id), buf);
      channelsOut[id] = {
        messageCount: n,
        totalRows: w.totalRows,
        payloadBytes: payload.length,
        transcriptCrc32,
        indexBytes: buf.length,
        indexCrc32: idxCrc,
      };
      totalMessages += n;
      totalRows += w.totalRows;
    }
    manifest = { format: FORMAT, version: VERSION, wrapWidth: WRAP_WIDTH, replySnippetCells: REPLY_SNIPPET_CELLS, readAhead: READ_AHEAD, channels: channelsOut, totals: { messages: totalMessages, totalRows } };
    fs.writeFileSync(path.join(dataDir, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
    for (const w of writers.values()) if (w.fd >= 0) fs.closeSync(w.fd);
    writers = null;
    ready = true;
    const perChannel = meta.channelIds.map((id) => ({ id, messages: channelsOut[id].messageCount, rows: channelsOut[id].totalRows }));
    return { channels: meta.channelIds.length, totalMessages, totalRows, perChannel };
  }

  function closeActive() {
    if (active && active.fd >= 0) {
      try { fs.closeSync(active.fd); } catch { /* ignore */ }
    }
    active = null;
  }

  function loadChannelIndex(id) {
    const m = manifest.channels[id];
    const tPath = transcriptPath(id);
    let fd;
    try {
      fd = fs.openSync(tPath, 'r');
    } catch (err) {
      fail('CORRUPT_TRANSCRIPT', `cannot open transcript for ${id}: ${err.message}`);
    }
    const closeFd = () => { try { fs.closeSync(fd); } catch { /* ignore */ } };
    let size;
    try { size = fs.fstatSync(fd).size; } catch (err) { closeFd(); fail('IO', `fstat transcript failed: ${err.message}`); }
    if (size !== m.payloadBytes) {
      closeFd();
      fail('CORRUPT_TRANSCRIPT', `transcript size ${size} does not match manifest ${m.payloadBytes} for ${id}`);
    }
    let raw;
    try { raw = fs.readFileSync(indexPath(id)); } catch (err) { closeFd(); fail('CORRUPT_INDEX', `cannot read index for ${id}: ${err.message}`); }
    const n = m.messageCount;
    const lay = indexLayout(n);
    if (raw.length !== lay.totalBytes) {
      closeFd();
      fail('CORRUPT_INDEX', `index size ${raw.length} != expected ${lay.totalBytes} for ${id}`);
    }
    const storedCrc = raw.readUInt32LE(lay.bodyLen);
    if (crc32(raw, 0, lay.bodyLen) !== storedCrc) {
      closeFd();
      fail('CORRUPT_INDEX', `index checksum mismatch for ${id}`);
    }
    if (raw.subarray(0, 8).toString('ascii') !== MAGIC || raw.readUInt32LE(8) !== VERSION) {
      closeFd();
      fail('CORRUPT_INDEX', `index magic/version mismatch for ${id}`);
    }
    const hdrN = raw.readUInt32LE(12);
    const hdrRows = raw.readUInt32LE(16);
    const hdrPayload = raw.readUInt32LE(20);
    const hdrCrc = raw.readUInt32LE(24);
    if (hdrN !== n || hdrRows !== m.totalRows || hdrPayload !== m.payloadBytes || hdrCrc !== m.transcriptCrc32) {
      closeFd();
      fail('CORRUPT_INDEX', `index header does not match manifest for ${id}`);
    }
    // Copy into an aligned ArrayBuffer so typed-array views are legal.
    const ab = new ArrayBuffer(lay.bodyLen);
    new Uint8Array(ab).set(raw.subarray(0, lay.bodyLen));
    const offsets = new Uint32Array(ab, lay.offsets, n);
    const lengths = new Uint32Array(ab, lay.lengths, n);
    const rowStarts = new Uint32Array(ab, lay.rowStarts, n + 1);
    const crcs = new Uint32Array(ab, lay.crcs, n);
    const sortedBytes = new Uint8Array(ab, lay.sorted, n * 12);
    if (rowStarts[0] !== 0 || rowStarts[n] !== m.totalRows) {
      closeFd();
      fail('CORRUPT_INDEX', `rowStarts endpoints invalid for ${id}`);
    }
    let expectedOff = 0;
    let prevId = null;
    for (let i = 0; i < n; i++) {
      if (rowStarts[i + 1] < rowStarts[i]) { closeFd(); fail('CORRUPT_INDEX', `rowStarts not monotonic for ${id}`); }
      if (offsets[i] !== expectedOff) { closeFd(); fail('CORRUPT_INDEX', `offset chain broken at ${i} for ${id}`); }
      if (offsets[i] + lengths[i] + 1 > m.payloadBytes) { closeFd(); fail('CORRUPT_INDEX', `record ${i} exceeds payload for ${id}`); }
      expectedOff = offsets[i] + lengths[i] + 1;
      const sOff = i * 12;
      let idStr = '';
      for (let k = 0; k < 8; k++) {
        const b = sortedBytes[sOff + k];
        if (b === 0) break;
        idStr += String.fromCharCode(b);
      }
      const idx = sortedBytes[sOff + 8] | (sortedBytes[sOff + 9] << 8) | (sortedBytes[sOff + 10] << 16) | (sortedBytes[sOff + 11] << 24);
      if (idStr.length === 0 || idx < 0 || idx >= n) { closeFd(); fail('CORRUPT_INDEX', `bad sorted id entry ${i} for ${id}`); }
      if (prevId !== null && !(prevId < idStr)) { closeFd(); fail('CORRUPT_INDEX', `sorted id table not sorted at ${i} for ${id}`); }
      prevId = idStr;
    }
    if (expectedOff !== m.payloadBytes) {
      closeFd();
      fail('CORRUPT_INDEX', `payload length chain mismatch for ${id}: ${expectedOff} vs ${m.payloadBytes}`);
    }
    return { id, fd, n, totalRows: m.totalRows, payloadBytes: m.payloadBytes, transcriptCrc32: m.transcriptCrc32, offsets, lengths, rowStarts, crcs, sortedBytes };
  }

  async function switchChannel(channel) {
    validateChannelId(channel);
    if (!meta.channelMap.has(channel)) fail('UNKNOWN_CHANNEL', `unknown channel ${channel}`);
    if (!ready) fail('NOT_READY', 'host is not finalized');
    if (active && active.id === channel) {
      return { channel, messageCount: active.n, totalRows: active.totalRows, indexBytes: active.indexBytes, cold: false };
    }
    closeActive();
    const idx = loadChannelIndex(channel);
    idx.indexBytes = manifest.channels[channel].indexBytes;
    active = idx;
    counters.indexLoads++;
    counters.channelSwitches++;
    return { channel, messageCount: active.n, totalRows: active.totalRows, indexBytes: active.indexBytes, cold: true };
  }

  function upperBound(arr, len, value) {
    let lo = 0;
    let hi = len;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (arr[mid] <= value) lo = mid + 1;
      else hi = mid;
    }
    return lo;
  }

  function findIndexById(id) {
    const n = active.n;
    const key = encodeId(id);
    let lo = 0;
    let hi = n - 1;
    const sb = active.sortedBytes;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      const off = mid * 12;
      let cmp = 0;
      for (let k = 0; k < 8; k++) {
        const a = sb[off + k];
        const b = key[k];
        if (a !== b) { cmp = a < b ? -1 : 1; break; }
      }
      if (cmp === 0) return sb[off + 8] | (sb[off + 9] << 8) | (sb[off + 10] << 16) | (sb[off + 11] << 24);
      if (cmp < 0) lo = mid + 1;
      else hi = mid - 1;
    }
    return -1;
  }

  function getMessage(ch, idx) {
    const key = `${ch}\u0000m\u0000${idx}`;
    const hit = caches.messages.get(key);
    if (hit !== undefined) return hit;
    if (!active || active.id !== ch) fail('STATE', 'channel is not active');
    const offset = active.offsets[idx];
    const len = active.lengths[idx];
    if (offset + len > active.payloadBytes) fail('CORRUPT_RECORD', `record ${idx} out of bounds in ${ch}`);
    const buf = Buffer.allocUnsafe(len);
    let got = 0;
    try { got = fs.readSync(active.fd, buf, 0, len, offset); } catch (err) { fail('IO', `read failed for ${ch}:${idx}: ${err.message}`); }
    counters.diskReads++;
    counters.diskBytesRead += len;
    if (got !== len) fail('CORRUPT_RECORD', `short read for ${ch}:${idx} (${got}/${len})`);
    if (crc32(buf) !== active.crcs[idx]) fail('CORRUPT_RECORD', `checksum mismatch for ${ch}:${idx}`);
    let msg;
    try {
      msg = JSON.parse(buf.toString('utf8'));
    } catch (err) {
      fail('CORRUPT_RECORD', `invalid JSON for ${ch}:${idx}: ${err.message}`);
    }
    try {
      validateMessage(msg, meta);
    } catch (err) {
      fail('CORRUPT_RECORD', `record ${ch}:${idx} failed validation: ${err.message}`);
    }
    if (msg.channel !== ch) fail('CORRUPT_RECORD', `record ${ch}:${idx} belongs to channel ${msg.channel}`);
    counters.parsedMessages++;
    caches.messages.set(key, msg, len + 48);
    return msg;
  }

  function getTokens(ch, idx) {
    const key = `${ch}\u0000t\u0000${idx}`;
    const hit = caches.tokens.get(key);
    if (hit !== undefined) return hit;
    const msg = getMessage(ch, idx);
    const body = buildBody(msg, meta);
    const bytes = Buffer.byteLength(JSON.stringify(body), 'utf8') + 64;
    caches.tokens.set(key, body, bytes);
    return body;
  }

  function getEmbed(ch, idx) {
    const key = `${ch}\u0000e\u0000${idx}`;
    const hit = caches.embeds.get(key);
    if (hit !== undefined) return hit;
    const msg = getMessage(ch, idx);
    const part = computeEmbedPart(msg);
    const bytes = Buffer.byteLength(JSON.stringify(part), 'utf8') + 48;
    caches.embeds.set(key, part, bytes);
    return part;
  }

  function getReplyLine(ch, targetId) {
    const key = `${ch}\u0000r\u0000${targetId}`;
    const hit = caches.replies.get(key);
    if (hit !== undefined) return hit;
    const targetIdx = findIndexById(targetId);
    if (targetIdx < 0) fail('CORRUPT_RECORD', `reply target ${targetId} missing from index for ${ch}`);
    counters.replyLookups++;
    const tmsg = getMessage(ch, targetIdx);
    const tbody = getTokens(ch, targetIdx);
    const preview = previewText(tmsg, tbody);
    const line = replyLineFor(meta.userMap.get(tmsg.author).handle, preview);
    caches.replies.set(key, line, Buffer.byteLength(line, 'utf8') + 32);
    return line;
  }

  function getRows(ch, idx) {
    const key = `${ch}\u0000x\u0000${idx}`;
    const hit = caches.rows.get(key);
    if (hit !== undefined) return hit;
    const msg = getMessage(ch, idx);
    const body = getTokens(ch, idx);
    const embedPart = msg.embed ? getEmbed(ch, idx) : null;
    const attachmentPart = computeAttachmentPart(msg);
    const reactionPart = computeReactionPart(msg);
    const replyLine = msg.reply_to !== undefined ? getReplyLine(ch, msg.reply_to) : null;
    const rows = bodyFromParts(body, embedPart, attachmentPart, reactionPart, replyLine, msg, meta);
    const expected = active.rowStarts[idx + 1] - active.rowStarts[idx];
    if (rows.length !== expected) {
      fail('CORRUPT_INDEX', `row count mismatch for ${ch}:${idx}: rendered ${rows.length}, index says ${expected}`);
    }
    const counts = countsFor(msg, body);
    const entry = { rows, counts };
    caches.rows.set(key, entry, rowsBytes(rows));
    counters.rowsComputed++;
    return entry;
  }

  function renderViewport(channel, scrollLine, rows, cols) {
    validateChannelId(channel);
    if (!meta.channelMap.has(channel)) fail('UNKNOWN_CHANNEL', `unknown channel ${channel}`);
    if (!ready) fail('NOT_READY', 'host is not finalized');
    validateViewportArgs(scrollLine, rows, cols);
    if (!active || active.id !== channel) {
      closeActive();
      const idx = loadChannelIndex(channel);
      idx.indexBytes = manifest.channels[channel].indexBytes;
      active = idx;
      counters.indexLoads++;
      counters.channelSwitches++;
    }
    const totalRows = active.totalRows;
    if (scrollLine < 0 || scrollLine >= totalRows) fail('RANGE_SCROLL', `scrollLine ${scrollLine} outside 0..${totalRows - 1}`);
    const end = Math.min(totalRows, scrollLine + rows) - 1;
    const n = active.n;
    const rs = active.rowStarts;
    const firstIdx = upperBound(rs, n + 1, scrollLine) - 1;
    const lastIdx = upperBound(rs, n + 1, end) - 1;
    const beforeParsed = counters.parsedMessages;
    const texts = [];
    let clippedRows = 0;
    let maxRowCells = 0;
    const counts = zeroCounts();
    for (let i = firstIdx; i <= lastIdx; i++) {
      const entry = getRows(channel, i);
      const start = rs[i];
      const stop = rs[i + 1] - 1;
      const from = Math.max(scrollLine, start);
      const to = Math.min(end, stop);
      for (let line = from; line <= to; line++) {
        const c = clipRow(entry.rows[line - start], cols);
        texts.push(c.text);
        if (c.clipped) clippedRows++;
        if (c.cells > maxRowCells) maxRowCells = c.cells;
      }
      addCounts(counts, entry.counts);
    }
    // Bounded read-ahead: parse at most READ_AHEAD following records into the message cache.
    const aheadLimit = Math.min(n - 1, lastIdx + READ_AHEAD);
    for (let k = lastIdx + 1; k <= aheadLimit; k++) {
      getMessage(channel, k);
      counters.readAheadMessages++;
    }
    const parsedThis = counters.parsedMessages - beforeParsed;
    if (parsedThis > counters.maxMessagesParsedPerViewport) counters.maxMessagesParsedPerViewport = parsedThis;
    const text = texts.join('\n');
    const digest = sha256Hex(text);
    const metrics = makeMetrics({
      channel, scrollLine, cols, visibleRows: texts.length, totalRows,
      channelMessages: n, clippedRows, maxRowCells, text, counts,
    }, digest);
    counters.viewportCalls++;
    return { text, metrics };
  }

  // Full-file integrity check for one channel (O(payload) verification, not used on the hot path).
  function verifyChannel(channel) {
    validateChannelId(channel);
    if (!meta.channelMap.has(channel)) fail('UNKNOWN_CHANNEL', `unknown channel ${channel}`);
    if (!ready) fail('NOT_READY', 'host is not finalized');
    const m = manifest.channels[channel];
    let payload;
    try { payload = fs.readFileSync(transcriptPath(channel)); } catch (err) { fail('CORRUPT_TRANSCRIPT', `cannot read transcript: ${err.message}`); }
    if (payload.length !== m.payloadBytes) fail('CORRUPT_TRANSCRIPT', 'transcript size mismatch');
    const crc = crc32(payload);
    if (crc !== m.transcriptCrc32) fail('CORRUPT_TRANSCRIPT', 'transcript checksum mismatch');
    return { channel, ok: true, payloadBytes: payload.length, transcriptCrc32: crc };
  }

  function getStats() {
    const cacheStats = {};
    for (const name of Object.keys(caches)) cacheStats[name] = caches[name].stats();
    const diskChannels = manifest
      ? meta.channelIds.map((id) => ({
        id,
        messages: manifest.channels[id].messageCount,
        totalRows: manifest.channels[id].totalRows,
        transcriptBytes: manifest.channels[id].payloadBytes,
        indexBytes: manifest.channels[id].indexBytes,
      }))
      : [];
    const peaks = {};
    for (const name of Object.keys(cacheStats)) {
      peaks[name] = { peakBytes: cacheStats[name].peakBytes, peakEntries: cacheStats[name].peakEntries };
    }
    return {
      variant: 'optimized',
      ready,
      mode,
      activeChannel: active ? active.id : null,
      wrapWidth: WRAP_WIDTH,
      replySnippetCells: REPLY_SNIPPET_CELLS,
      readAhead: READ_AHEAD,
      channels: meta.channelIds.length,
      cacheCaps: capConfig,
      caches: cacheStats,
      cachePeaks: peaks,
      disk: {
        activeIndexBytes: active ? active.indexBytes : 0,
        diskReads: counters.diskReads,
        diskBytesRead: counters.diskBytesRead,
        indexLoads: counters.indexLoads,
        channels: diskChannels,
      },
      counters: { ...counters },
    };
  }

  function close() {
    closeActive();
  }

  return { variant: 'optimized', meta, appendMessage, finalize, switchChannel, renderViewport, verifyChannel, getStats, close };
}
