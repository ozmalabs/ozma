import { createHash } from 'node:crypto';

export function sha256Hex(text) {
  return createHash('sha256').update(text, 'utf8').digest('hex');
}

// Canonical metrics object (key order fixed). Hosts call this; reference.mjs builds its own
// object with the same fields to stay an independent implementation.
export function makeMetrics(p, digest) {
  const text = p.text;
  return {
    channel: p.channel,
    scrollLine: p.scrollLine,
    rows: p.visibleRows,
    cols: p.cols,
    totalRows: p.totalRows,
    channelMessages: p.channelMessages,
    firstLine: p.scrollLine,
    lastLine: p.scrollLine + p.visibleRows - 1,
    clippedRows: p.clippedRows,
    maxRowCells: p.maxRowCells,
    textChars: [...text].length,
    textBytes: Buffer.byteLength(text, 'utf8'),
    digest,
    counts: {
      codeLines: p.counts.codeLines,
      tokens: p.counts.tokens,
      embeds: p.counts.embeds,
      attachments: p.counts.attachments,
      reactionTypes: p.counts.reactionTypes,
      reactionTotal: p.counts.reactionTotal,
      replies: p.counts.replies,
      mentions: p.counts.mentions,
    },
  };
}
