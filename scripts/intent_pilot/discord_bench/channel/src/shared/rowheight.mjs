// Allocation-light row-height counter for index construction at ingest time.
// Mirrors wrapSpans()/bodyFromParts() row counts exactly, but never materializes display rows.
// Verified against the full renderer for every message by tests and the parity harness.
import {
  WRAP_WIDTH, inlineSpans, highlightLine, headerRow, formatBytes, sortedReactionKeys,
} from './render.mjs';
import { charWidth } from './width.mjs';
import { fnv1a } from './prng.mjs';

class LineCounter {
  constructor(width) {
    this.W = width;
    this.lines = 0;
    this.w = 0;
    this.hasChars = false;
  }
  flush() {
    this.lines++;
    this.w = 0;
    this.hasChars = false;
  }
  feedSpans(spans) {
    for (const sp of spans) this.feedText(sp.t);
    return this;
  }
  feedText(text) {
    const W = this.W;
    let i = 0;
    while (i < text.length) {
      const ch = text[i];
      if (ch === '\n') { this.flush(); i++; continue; }
      if (ch === ' ') {
        // Incremental space handling is equivalent to addSpaces(runLength).
        if (this.w > 0) {
          if (this.w + 1 <= W) { this.w += 1; this.hasChars = true; }
          else this.flush();
        }
        i++;
        continue;
      }
      let j = i + 1;
      while (j < text.length && text[j] !== '\n' && text[j] !== ' ') j++;
      const word = text.slice(i, j);
      let ww = 0;
      for (const wc of word) ww += charWidth(wc);
      if (this.w > 0 && this.w + ww > W) this.flush();
      for (const wc of word) {
        const cw = charWidth(wc);
        if (this.w + cw > W) this.flush();
        this.w += cw;
        this.hasChars = true;
      }
      i = j;
    }
    return this;
  }
  finish() {
    if (this.hasChars || this.lines === 0) this.lines++;
    return this.lines;
  }
}

function wrappedCount(spans) {
  const c = new LineCounter(WRAP_WIDTH);
  c.feedSpans(spans);
  return c.finish();
}

export function rowCountLean(msg, meta) {
  let total = 0;
  if (msg.reply_to !== undefined) total += 1; // reply line is always <= 67 cells < 72
  total += 1; // header row (raw push)
  if (msg.kind === 'code') {
    if (msg.text && msg.text.length > 0) total += wrappedCount(inlineSpans(msg.text, meta));
    const lines = msg.code.source.split('\n');
    total += 2; // `┌─ code:...` and `└─ end code` raw rows
    for (let i = 0; i < lines.length; i++) {
      const gutter = { t: `▏${String(i + 1).padStart(3, ' ')} `, s: 'code_gutter' };
      total += wrappedCount([gutter, ...highlightLine(lines[i], msg.code.lang)]);
    }
  } else if (typeof msg.text === 'string' && msg.text.length > 0) {
    total += wrappedCount(inlineSpans(msg.text, meta));
  }
  if (msg.embed) {
    const e = msg.embed;
    total += wrappedCount([{ t: `╭─ embed: ${e.title}`, s: 'embed_title' }]);
    if (e.description) total += wrappedCount([{ t: e.description, s: 'embed_desc' }]);
    if (e.fields) {
      for (const f of e.fields) {
        total += wrappedCount([{ t: `│ ${f.name}: `, s: 'embed_field' }, { t: f.value, s: 'embed_value' }]);
      }
    }
    total += wrappedCount([{ t: e.footer ? `╰─ ${e.footer}` : '╰─', s: 'embed_footer' }]);
  }
  if (msg.attachments) {
    for (const a of msg.attachments) {
      total += wrappedCount([{ t: `📎 ${a.name} (${formatBytes(a.size)}, ${a.mime})`, s: 'attachment' }]);
      const hash = fnv1a(a.name).toString(16).padStart(8, '0');
      let l2;
      if (a.mime.startsWith('image/')) l2 = `▦ preview ${a.width}x${a.height} [${hash}]`;
      else {
        const dot = a.name.lastIndexOf('.');
        const ext = dot > 0 ? a.name.slice(dot + 1).toLowerCase().replace(/[^a-z0-9]/g, '').slice(0, 8) || 'file' : 'file';
        l2 = `▤ ${ext} preview [${hash}]`;
      }
      total += wrappedCount([{ t: l2, s: 'attachment_preview' }]);
    }
  }
  const keys = sortedReactionKeys(msg);
  if (keys.length > 0) {
    const line = keys.map((k) => `[${k} ${msg.reactions[k]}]`).join(' ');
    total += wrappedCount([{ t: line, s: 'reaction' }]);
  }
  return total;
}
