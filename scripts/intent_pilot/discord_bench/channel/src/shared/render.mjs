// Shared deterministic renderer used by BOTH hosts (baseline derives eagerly at ingest,
// optimized lazily for the viewport). An independent implementation lives in reference.mjs.
//
// Layout contract (independent of viewport height/cols):
//   * Every message renders to display rows wrapped at WRAP_WIDTH cells.
//   * A viewport is a slice [scrollLine, scrollLine+rows) of those rows, each row clipped
//     to `cols` cells (overflow becomes a trailing '…').
import { charWidth, clipRow } from './width.mjs';
import { fnv1a } from './prng.mjs';

export const WRAP_WIDTH = 72;
export const REPLY_SNIPPET_CELLS = 40;

export function formatBytes(n) {
  if (n < 1024) return `${n} B`;
  const units = ['KiB', 'MiB', 'GiB', 'TiB'];
  let v = n / 1024;
  let u = 0;
  while (v >= 1024 && u < units.length - 1) { v /= 1024; u++; }
  return `${v.toFixed(1)} ${units[u]}`;
}

export function formatTime(ts) {
  const d = new Date(ts);
  const hh = String(d.getUTCHours()).padStart(2, '0');
  const mm = String(d.getUTCMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

function pushSpan(out, text, style) {
  if (!text) return;
  const last = out[out.length - 1];
  if (last && last.s === style) last.t += text;
  else out.push({ t: text, s: style });
}

function isWs(ch) {
  return ch === ' ' || ch === '\n' || ch === '\t';
}

function findClosing(text, marker, from, allowDoubleStar) {
  let j = from;
  while (j <= text.length - marker.length) {
    if (text.startsWith(marker, j)) {
      const before = text[j - 1];
      const after = text[j + marker.length];
      let ok = j > from && !isWs(before);
      if (ok && marker === '*' && (after === '*' || before === '*')) ok = false;
      if (ok && marker === '**' && allowDoubleStar !== true) {
        // exact '**' match is fine even adjacent to other '*'
      }
      if (ok) return j;
      j += marker.length;
    } else j++;
  }
  return -1;
}

export function inlineSpans(text, meta) {
  const out = [];
  let plain = '';
  const flush = () => { if (plain) { pushSpan(out, plain, 'plain'); plain = ''; } };
  let i = 0;
  while (i < text.length) {
    const ch = text[i];
    if ((ch === '*' || ch === '~') && text[i + 1] === ch) {
      const marker = ch + ch;
      const after = text[i + 2];
      if (after !== undefined && !isWs(after) && (marker !== '**' || after !== '*')) {
        const j = findClosing(text, marker, i + 2, marker === '**');
        if (j !== -1) {
          flush();
          pushSpan(out, text.slice(i + 2, j), marker === '**' ? 'bold' : 'strike');
          i = j + 2;
          continue;
        }
      }
      plain += ch;
      i++;
      continue;
    }
    if (ch === '*') {
      const after = text[i + 1];
      if (after !== undefined && !isWs(after) && after !== '*') {
        const j = findClosing(text, '*', i + 1, false);
        if (j !== -1) {
          flush();
          pushSpan(out, text.slice(i + 1, j), 'italic');
          i = j + 1;
          continue;
        }
      }
      plain += ch;
      i++;
      continue;
    }
    if (ch === '`') {
      let j = i + 1;
      while (j < text.length && text[j] !== '`' && text[j] !== '\n') j++;
      if (j < text.length && text[j] === '`' && j > i + 1) {
        flush();
        pushSpan(out, text.slice(i + 1, j), 'code');
        i = j + 1;
        continue;
      }
      plain += ch;
      i++;
      continue;
    }
    if (ch === '[') {
      const mid = text.indexOf('](', i + 1);
      const nl = text.indexOf('\n', i + 1);
      if (mid !== -1 && (nl === -1 || mid < nl) && mid > i + 1) {
        const close = text.indexOf(')', mid + 2);
        const nl2 = text.indexOf('\n', mid + 2);
        if (close !== -1 && (nl2 === -1 || close < nl2) && close > mid + 2) {
          flush();
          pushSpan(out, text.slice(i + 1, mid), 'link');
          pushSpan(out, ' (', 'plain');
          pushSpan(out, text.slice(mid + 2, close), 'url');
          pushSpan(out, ')', 'plain');
          i = close + 1;
          continue;
        }
      }
      plain += ch;
      i++;
      continue;
    }
    if (ch === '<' && text[i + 1] === '@') {
      const m = /^<@!?([A-Za-z0-9_-]{1,8})>/.exec(text.slice(i, i + 16));
      if (m && meta.userMap.has(m[1])) {
        flush();
        pushSpan(out, '@' + meta.userMap.get(m[1]).handle, 'mention');
        i += m[0].length;
        continue;
      }
      plain += ch;
      i++;
      continue;
    }
    if (ch === '<' && text[i + 1] === '#') {
      const m = /^<#([a-z0-9_-]{1,32})>/.exec(text.slice(i, i + 40));
      if (m && meta.channelMap.has(m[1])) {
        flush();
        pushSpan(out, '#' + m[1], 'channel');
        i += m[0].length;
        continue;
      }
      plain += ch;
      i++;
      continue;
    }
    plain += ch;
    i++;
  }
  flush();
  return out;
}

const KEYWORDS = {
  js: new Set(['const', 'let', 'var', 'function', 'return', 'if', 'else', 'for', 'while', 'of', 'in', 'new', 'class', 'import', 'from', 'export', 'default', 'async', 'await', 'try', 'catch', 'throw', 'typeof', 'null', 'undefined', 'true', 'false']),
  py: new Set(['def', 'return', 'if', 'elif', 'else', 'for', 'while', 'in', 'import', 'from', 'as', 'class', 'with', 'try', 'except', 'raise', 'pass', 'None', 'True', 'False', 'lambda', 'yield', 'async', 'await', 'not', 'and', 'or']),
  rust: new Set(['fn', 'let', 'mut', 'pub', 'struct', 'enum', 'impl', 'trait', 'for', 'in', 'if', 'else', 'match', 'return', 'use', 'crate', 'mod', 'self', 'Self', 'Some', 'None', 'Ok', 'Err', 'async', 'await', 'where', 'loop', 'while']),
  sh: new Set(['if', 'then', 'else', 'fi', 'for', 'do', 'done', 'case', 'esac', 'function', 'echo', 'export', 'local', 'return', 'set']),
  json: new Set(['true', 'false', 'null']),
  txt: new Set([]),
};

const DIGIT = /[0-9]/;
const IDENT_START = /[A-Za-z_$]/;
const IDENT_PART = /[A-Za-z0-9_$]/;
const SPACE_CH = /[ \t]/;

export function highlightLine(line, lang) {
  const out = [];
  const kw = KEYWORDS[lang] || KEYWORDS.txt;
  const comment = lang === 'py' || lang === 'sh' ? '#' : lang === 'txt' ? null : '//';
  const n = line.length;
  let i = 0;
  while (i < n) {
    const ch = line[i];
    if (comment && line.startsWith(comment, i)) {
      pushSpan(out, line.slice(i), 'code_cmt');
      break;
    }
    if (ch === '"' || ch === "'" || ch === '`') {
      let j = i + 1;
      while (j < n) {
        if (line[j] === '\\') { j += 2; continue; }
        if (line[j] === ch) { j++; break; }
        j++;
      }
      const end = Math.min(j, n);
      pushSpan(out, line.slice(i, end), 'code_str');
      i = end;
      continue;
    }
    if (DIGIT.test(ch)) {
      let j = i + 1;
      while (j < n && DIGIT.test(line[j])) j++;
      if (line[j] === '.' && j + 1 < n && DIGIT.test(line[j + 1])) {
        j++;
        while (j < n && DIGIT.test(line[j])) j++;
      }
      pushSpan(out, line.slice(i, j), 'code_num');
      i = j;
      continue;
    }
    if (IDENT_START.test(ch)) {
      let j = i + 1;
      while (j < n && IDENT_PART.test(line[j])) j++;
      const word = line.slice(i, j);
      pushSpan(out, word, kw.has(word) ? 'code_kw' : 'code_ident');
      i = j;
      continue;
    }
    if (SPACE_CH.test(ch)) {
      let j = i + 1;
      while (j < n && SPACE_CH.test(line[j])) j++;
      pushSpan(out, line.slice(i, j), 'code_ws');
      i = j;
      continue;
    }
    pushSpan(out, ch, 'code_punct');
    i++;
  }
  return out;
}

export function buildBody(msg, meta) {
  const blocks = [];
  if (msg.kind === 'code') {
    if (msg.text && msg.text.length > 0) blocks.push({ type: 'text', spans: inlineSpans(msg.text, meta) });
    const lines = msg.code.source.split('\n').map((ln) => highlightLine(ln, msg.code.lang));
    blocks.push({ type: 'code', lang: msg.code.lang, lines });
  } else if (typeof msg.text === 'string' && msg.text.length > 0) {
    blocks.push({ type: 'text', spans: inlineSpans(msg.text, meta) });
  }
  let tokenCount = 0;
  let mentions = 0;
  let codeLines = 0;
  for (const b of blocks) {
    if (b.type === 'text') {
      tokenCount += b.spans.length;
      for (const s of b.spans) if (s.s === 'mention') mentions++;
    } else {
      codeLines += b.lines.length;
      for (const ln of b.lines) tokenCount += ln.length;
    }
  }
  return { blocks, tokenCount, codeLines, mentions };
}

export function wrapSpans(spans, W) {
  const lines = [];
  let line = '';
  let lineW = 0;
  const flush = () => { lines.push(line); line = ''; lineW = 0; };
  const addSpaces = (n) => {
    if (lineW === 0) return;
    if (lineW + n <= W) { line += ' '.repeat(n); lineW += n; }
    else flush();
  };
  const addWord = (word) => {
    let ww = 0;
    for (const ch of word) ww += charWidth(ch);
    if (lineW > 0 && lineW + ww > W) flush();
    for (const ch of word) {
      const cw = charWidth(ch);
      if (lineW + cw > W) flush();
      line += ch;
      lineW += cw;
    }
  };
  for (const sp of spans) {
    const t = sp.t;
    let i = 0;
    while (i < t.length) {
      const ch = t[i];
      if (ch === '\n') { flush(); i++; continue; }
      let j = i + 1;
      if (ch === ' ') {
        while (j < t.length && t[j] === ' ') j++;
        addSpaces(j - i);
      } else {
        while (j < t.length && t[j] !== '\n' && t[j] !== ' ') j++;
        addWord(t.slice(i, j));
      }
      i = j;
    }
  }
  if (line !== '' || lines.length === 0) lines.push(line);
  return lines;
}

export function headerRow(msg, meta) {
  const u = meta.userMap.get(msg.author);
  let s = `${formatTime(msg.ts)} @${u.handle}`;
  if (u.bot) s += ' [BOT]';
  const f = msg.flags || {};
  if (f.edited) s += ' [edited]';
  if (f.pinned) s += ' [pinned]';
  return s;
}

export function computeEmbedPart(msg) {
  if (!msg.embed) return null;
  const e = msg.embed;
  const rows = [];
  rows.push(...wrapSpans([{ t: `╭─ embed: ${e.title}`, s: 'embed_title' }], WRAP_WIDTH));
  if (e.description) rows.push(...wrapSpans([{ t: e.description, s: 'embed_desc' }], WRAP_WIDTH));
  if (e.fields) {
    for (const f of e.fields) {
      rows.push(...wrapSpans([
        { t: `│ ${f.name}: `, s: 'embed_field' },
        { t: f.value, s: 'embed_value' },
      ], WRAP_WIDTH));
    }
  }
  rows.push(...wrapSpans([{ t: e.footer ? `╰─ ${e.footer}` : '╰─', s: 'embed_footer' }], WRAP_WIDTH));
  return { rows };
}

export function computeAttachmentPart(msg) {
  if (!msg.attachments || msg.attachments.length === 0) return null;
  const rows = [];
  const previews = [];
  for (const a of msg.attachments) {
    const l1 = `📎 ${a.name} (${formatBytes(a.size)}, ${a.mime})`;
    const hash = fnv1a(a.name).toString(16).padStart(8, '0');
    let l2;
    if (a.mime.startsWith('image/')) {
      l2 = `▦ preview ${a.width}x${a.height} [${hash}]`;
    } else {
      const dot = a.name.lastIndexOf('.');
      const ext = dot > 0 ? a.name.slice(dot + 1).toLowerCase().replace(/[^a-z0-9]/g, '').slice(0, 8) || 'file' : 'file';
      l2 = `▤ ${ext} preview [${hash}]`;
    }
    previews.push({ name: a.name, lines: [l1, l2] });
    rows.push(...wrapSpans([{ t: l1, s: 'attachment' }], WRAP_WIDTH));
    rows.push(...wrapSpans([{ t: l2, s: 'attachment_preview' }], WRAP_WIDTH));
  }
  return { rows, previews };
}

export function sortedReactionKeys(msg) {
  if (!msg.reactions) return [];
  return Object.keys(msg.reactions).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
}

export function computeReactionPart(msg) {
  const keys = sortedReactionKeys(msg);
  if (keys.length === 0) return { rows: [], keys: [] };
  const line = keys.map((k) => `[${k} ${msg.reactions[k]}]`).join(' ');
  return { rows: wrapSpans([{ t: line, s: 'reaction' }], WRAP_WIDTH), keys };
}

export function textOfBody(body) {
  let s = '';
  for (const b of body.blocks) {
    if (b.type !== 'text') continue;
    for (const sp of b.spans) s += sp.t;
  }
  return s;
}

export function previewText(msg, body) {
  let raw;
  if (msg.kind === 'code') {
    if (msg.text && msg.text.length > 0) raw = textOfBody(body);
    else raw = `code(${msg.code.lang}): ${msg.code.source.split('\n')[0]}`;
  } else if (msg.kind === 'embed') {
    raw = msg.embed.title + (msg.embed.description ? ` — ${msg.embed.description}` : '');
  } else if (msg.kind === 'attachment') {
    if (msg.text && msg.text.length > 0) raw = textOfBody(body);
    else raw = msg.attachments[0].name;
  } else {
    raw = textOfBody(body);
  }
  return raw.replace(/\s+/g, ' ').trim();
}

export function replyLineFor(handle, previewNormalized) {
  const snippet = clipRow(previewNormalized, REPLY_SNIPPET_CELLS).text;
  return `↳ @${handle}: "${snippet}"`;
}

export function makeReplyLine(targetMsg, meta, targetBody) {
  const prev = previewText(targetMsg, targetBody);
  const handle = meta.userMap.get(targetMsg.author).handle;
  return replyLineFor(handle, prev);
}

export function bodyFromParts(body, embedPart, attachmentPart, reactionPart, replyLine, msg, meta) {
  const rows = [];
  if (replyLine) rows.push(...wrapSpans([{ t: replyLine, s: 'reply' }], WRAP_WIDTH));
  rows.push(headerRow(msg, meta));
  for (const b of body.blocks) {
    if (b.type === 'text') {
      rows.push(...wrapSpans(b.spans, WRAP_WIDTH));
    } else {
      rows.push(`┌─ code:${b.lang} (${b.lines.length} lines)`);
      for (let i = 0; i < b.lines.length; i++) {
        const gutter = { t: `▏${String(i + 1).padStart(3, ' ')} `, s: 'code_gutter' };
        rows.push(...wrapSpans([gutter, ...b.lines[i]], WRAP_WIDTH));
      }
      rows.push('└─ end code');
    }
  }
  if (embedPart) rows.push(...embedPart.rows);
  if (attachmentPart) rows.push(...attachmentPart.rows);
  if (reactionPart) rows.push(...reactionPart.rows);
  return rows;
}

export function countsFor(msg, body) {
  const keys = msg.reactions ? Object.keys(msg.reactions) : [];
  let reactionTotal = 0;
  for (const k of keys) reactionTotal += msg.reactions[k];
  return {
    codeLines: body.codeLines,
    tokens: body.tokenCount,
    embeds: msg.embed ? 1 : 0,
    attachments: msg.attachments ? msg.attachments.length : 0,
    reactionTypes: keys.length,
    reactionTotal,
    replies: msg.reply_to ? 1 : 0,
    mentions: body.mentions,
  };
}

// Row height for indexing during ingest. A reply row is always exactly one display row:
// "↳ @" (3) + handle (<=20) + ': "' (3) + snippet (<=40) + '"' (1) = at most 67 < 72 cells.
// The placeholder keeps the row count identical without resolving the reply target's text.
export function rowCountFor(msg, meta) {
  const placeholder = msg.reply_to ? '↳' : null;
  const body = buildBody(msg, meta);
  const rows = bodyFromParts(body, computeEmbedPart(msg), computeAttachmentPart(msg), computeReactionPart(msg), placeholder, msg, meta);
  return rows.length;
}

export function zeroCounts() {
  return { codeLines: 0, tokens: 0, embeds: 0, attachments: 0, reactionTypes: 0, reactionTotal: 0, replies: 0, mentions: 0 };
}

export function addCounts(acc, c) {
  acc.codeLines += c.codeLines;
  acc.tokens += c.tokens;
  acc.embeds += c.embeds;
  acc.attachments += c.attachments;
  acc.reactionTypes += c.reactionTypes;
  acc.reactionTotal += c.reactionTotal;
  acc.replies += c.replies;
  acc.mentions += c.mentions;
}

// Full eager analysis (baseline + reference shape): returns the separately derived pieces.
export function analyseMessage(msg, meta, replyLine) {
  const body = buildBody(msg, meta);
  const embedPart = computeEmbedPart(msg);
  const attachmentPart = computeAttachmentPart(msg);
  const reactionPart = computeReactionPart(msg);
  const rows = bodyFromParts(body, embedPart, attachmentPart, reactionPart, replyLine, msg, meta);
  const counts = countsFor(msg, body);
  return { body, embedPart, attachmentPart, reactionPart, rows, counts };
}
