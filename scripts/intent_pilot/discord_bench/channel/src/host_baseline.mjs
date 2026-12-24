// Host A (baseline): client-style store that mimics an already-virtualized Discord client.
// It retains every parsed message record and eagerly derived content (code token arrays,
// rendered/highlight rows, embeds, attachment previews, reaction maps, reply links and
// channel indexes), and renders only a virtualized viewport window by slicing rows.
// DOM nodes are NOT materialized; the comparison is against Host B, not a full DOM.
import { fail } from './shared/errors.mjs';
import { loadMeta } from './shared/meta.mjs';
import { clipRow } from './shared/width.mjs';
import {
  analyseMessage, previewText, replyLineFor, zeroCounts, addCounts,
  WRAP_WIDTH, REPLY_SNIPPET_CELLS,
} from './shared/render.mjs';
import { validateMessage, validateChannelId, validateViewportArgs } from './shared/validate.mjs';
import { sha256Hex, makeMetrics } from './shared/metrics.mjs';

export async function createHost(options = {}) {
  const { corpusDir } = options;
  const mode = options.mode || 'fresh';
  if (!corpusDir) fail('INVALID_ARGUMENT', 'corpusDir is required');
  if (mode !== 'fresh') fail('STATE', 'baseline host has no disk snapshot; open with mode "fresh"');
  const meta = loadMeta(corpusDir);
  const stores = new Map();
  for (const id of meta.channelIds) {
    stores.set(id, {
      id,
      messages: [],
      tokens: [],
      rows: [],
      rowStarts: [0],
      counts: [],
      embedParts: [],
      attachmentParts: [],
      reactionParts: [],
      reactionMaps: [],
      byId: new Map(),
      previews: new Map(),
      replyLinks: new Map(),
    });
  }
  let ready = false;
  let activeId = null;
  const counters = {
    messagesParsed: 0,
    rowsComputed: 0,
    repliesResolved: 0,
    viewportCalls: 0,
    rowsClipped: 0,
    channelSwitches: 0,
  };
  const retained = {
    messages: 0,
    tokenSpans: 0,
    codeLines: 0,
    embeds: 0,
    attachmentPreviews: 0,
    attachmentPreviewLines: 0,
    reactionMaps: 0,
    reactionEntries: 0,
    replyLinks: 0,
    rowBytes: 0,
  };

  function requireStore(channel) {
    validateChannelId(channel);
    const store = stores.get(channel);
    if (!store) fail('UNKNOWN_CHANNEL', `unknown channel ${channel}`);
    return store;
  }

  async function appendMessage(msg) {
    if (ready) fail('STATE', 'host is finalized; cannot append');
    validateMessage(msg, meta);
    const store = stores.get(msg.channel);
    if (store.byId.has(msg.id)) fail('INVALID_MESSAGE', `duplicate message id ${msg.id}`);
    let replyLine = null;
    let replyInfo = null;
    if (msg.reply_to !== undefined) {
      const ti = store.byId.get(msg.reply_to);
      if (ti === undefined) fail('INVALID_MESSAGE', `reply_to ${msg.reply_to} must reference an earlier message in the same channel`);
      const target = store.messages[ti];
      const targetHandle = meta.userMap.get(target.author).handle;
      replyLine = replyLineFor(targetHandle, store.previews.get(msg.reply_to));
      replyInfo = { targetId: msg.reply_to, targetHandle, replyLine };
    }
    // Eager derivation: everything a client store would precompute per message.
    const a = analyseMessage(msg, meta, replyLine);
    const preview = previewText(msg, a.body);
    const idx = store.messages.length;
    store.messages.push(msg);
    store.tokens.push(a.body);
    store.embedParts.push(a.embedPart);
    store.attachmentParts.push(a.attachmentPart);
    store.reactionParts.push(a.reactionPart);
    store.reactionMaps.push(msg.reactions ? { ...msg.reactions } : null);
    store.counts.push(a.counts);
    for (const r of a.rows) {
      store.rows.push(r);
      retained.rowBytes += Buffer.byteLength(r, 'utf8') + 16;
    }
    store.rowStarts.push(store.rows.length);
    store.byId.set(msg.id, idx);
    store.previews.set(msg.id, preview);
    if (replyInfo) store.replyLinks.set(msg.id, replyInfo);

    retained.messages++;
    retained.tokenSpans += a.body.tokenCount;
    retained.codeLines += a.body.codeLines;
    if (a.embedPart) retained.embeds++;
    if (a.attachmentPart) {
      retained.attachmentPreviews += a.attachmentPart.previews.length;
      retained.attachmentPreviewLines += a.attachmentPart.rows.length;
    }
    if (a.reactionPart && a.reactionPart.keys.length > 0) {
      retained.reactionMaps++;
      retained.reactionEntries += a.reactionPart.keys.length;
    }
    if (replyInfo) retained.replyLinks++;
    counters.messagesParsed++;
    counters.rowsComputed += a.rows.length;
    if (replyInfo) counters.repliesResolved++;
  }

  function finalize() {
    if (ready) fail('STATE', 'host already finalized');
    ready = true;
    let totalMessages = 0;
    let totalRows = 0;
    const perChannel = [];
    for (const id of meta.channelIds) {
      const s = stores.get(id);
      totalMessages += s.messages.length;
      totalRows += s.rows.length;
      perChannel.push({ id, messages: s.messages.length, rows: s.rows.length });
    }
    return { channels: meta.channelIds.length, totalMessages, totalRows, perChannel };
  }

  async function switchChannel(channel) {
    const store = requireStore(channel);
    if (activeId !== channel) {
      activeId = channel;
      counters.channelSwitches++;
    }
    return { channel, messageCount: store.messages.length, totalRows: store.rows.length, indexBytes: 0, cold: false };
  }

  function renderViewport(channel, scrollLine, rows, cols) {
    const store = requireStore(channel);
    if (!ready) fail('NOT_READY', 'host is not finalized');
    validateViewportArgs(scrollLine, rows, cols);
    if (activeId !== channel) {
      activeId = channel;
      counters.channelSwitches++;
    }
    const totalRows = store.rows.length;
    if (scrollLine < 0 || scrollLine >= totalRows) fail('RANGE_SCROLL', `scrollLine ${scrollLine} outside 0..${totalRows - 1}`);
    const end = Math.min(totalRows, scrollLine + rows) - 1;
    const texts = [];
    let clippedRows = 0;
    let maxRowCells = 0;
    for (let line = scrollLine; line <= end; line++) {
      const c = clipRow(store.rows[line], cols);
      texts.push(c.text);
      if (c.clipped) clippedRows++;
      if (c.cells > maxRowCells) maxRowCells = c.cells;
    }
    // Messages overlapping [scrollLine, end].
    const rs = store.rowStarts;
    const n = store.messages.length;
    let lo = 0;
    let hi = n;
    while (lo < hi) { const mid = (lo + hi) >> 1; if (rs[mid + 1] <= scrollLine) lo = mid + 1; else hi = mid; }
    const firstMsg = lo;
    lo = 0; hi = n;
    while (lo < hi) { const mid = (lo + hi) >> 1; if (rs[mid + 1] <= end) lo = mid + 1; else hi = mid; }
    const lastMsg = lo;
    const counts = zeroCounts();
    for (let i = firstMsg; i <= lastMsg; i++) addCounts(counts, store.counts[i]);

    const text = texts.join('\n');
    const digest = sha256Hex(text);
    const metrics = makeMetrics({
      channel, scrollLine, cols, visibleRows: texts.length, totalRows,
      channelMessages: n, clippedRows, maxRowCells, text, counts,
    }, digest);
    counters.viewportCalls++;
    counters.rowsClipped += clippedRows;
    return { text, metrics };
  }

  function getStats() {
    let indexEntries = 0;
    for (const s of stores.values()) indexEntries += s.rowStarts.length - 1;
    return {
      variant: 'baseline',
      ready,
      activeChannel: activeId,
      wrapWidth: WRAP_WIDTH,
      replySnippetCells: REPLY_SNIPPET_CELLS,
      channels: meta.channelIds.length,
      retained: {
        messages: retained.messages,
        bodyTokenArrays: retained.messages,
        tokenSpans: retained.tokenSpans,
        codeLines: retained.codeLines,
        renderedRows: counters.rowsComputed,
        rowBytes: retained.rowBytes,
        embedParts: retained.embeds,
        attachmentPreviews: retained.attachmentPreviews,
        attachmentPreviewLines: retained.attachmentPreviewLines,
        reactionMaps: retained.reactionMaps,
        reactionEntries: retained.reactionEntries,
        replyLinks: retained.replyLinks,
        channelIndexEntries: indexEntries,
        channelIndexes: stores.size,
      },
      counters: { ...counters, readAhead: 0, diskReads: 0, diskBytesRead: 0, indexLoads: 0, maxMessagesParsedPerViewport: counters.messagesParsed },
    };
  }

  function close() {
    activeId = null;
  }

  return { variant: 'baseline', meta, appendMessage, finalize, switchChannel, renderViewport, getStats, close };
}
