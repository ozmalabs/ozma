// Independent reference renderer ("oracle").
// Written from the layout contract without importing shared/render.mjs, shared/metrics.mjs
// or either host. It only reuses the Unicode cell-width range DATA and the corpus files.
// It deliberately takes the naive path: load every channel, render every row eagerly,
// then answer viewports by slicing and clipping rows.
import fs from 'node:fs';
import path from 'node:path';
import { createHash } from 'node:crypto';
import { ZERO_RANGES, WIDE_RANGES } from './shared/width.mjs';

export const REF_WRAP = 72;
export const REF_SNIPPET = 40;

// ---------- independent cell-width and clipping ----------
function cpIn(ranges, cp) {
  let low = 0;
  let high = ranges.length / 2 - 1;
  while (low <= high) {
    const mid = Math.floor((low + high) / 2);
    const start = ranges[2 * mid];
    const end = ranges[2 * mid + 1];
    if (cp < start) high = mid - 1;
    else if (cp > end) low = mid + 1;
    else return true;
  }
  return false;
}

function refCpWidth(cp) {
  if (cpIn(ZERO_RANGES, cp)) return 0;
  if (cpIn(WIDE_RANGES, cp)) return 2;
  return 1;
}

function refStrWidth(s) {
  let total = 0;
  for (const ch of s) total += refCpWidth(ch.codePointAt(0));
  return total;
}

function refCut(s, cols) {
  if (refStrWidth(s) <= cols) return { text: s, clipped: false, cells: refStrWidth(s) };
  const limit = cols - 1;
  let kept = '';
  let used = 0;
  for (const ch of s) {
    const w = refCpWidth(ch.codePointAt(0));
    if (used + w > limit) break;
    kept += ch;
    used += w;
  }
  return { text: kept + '…', clipped: true, cells: used + 1 };
}

// ---------- independent inline scanner / token arrays ----------
function addTok(list, text, style) {
  if (text.length === 0) return;
  if (list.length > 0 && list[list.length - 1].s === style) {
    list[list.length - 1].t = list[list.length - 1].t + text;
  } else {
    list.push({ t: text, s: style });
  }
}

function wsChar(c) {
  return c === ' ' || c === '\n' || c === '\t';
}

function scanInline(src, userMap, channelMap) {
  const spans = [];
  let buf = '';
  const spill = () => { if (buf.length > 0) { addTok(spans, buf, 'plain'); buf = ''; } };
  let i = 0;
  while (i < src.length) {
    const c = src[i];
    if ((c === '*' || c === '~') && src[i + 1] === c) {
      const marker = c + c;
      const nextCh = src[i + 2];
      const canOpen = nextCh !== undefined && !wsChar(nextCh) && !(marker === '**' && nextCh === '*');
      if (canOpen) {
        let found = -1;
        let j = i + 2;
        while (j <= src.length - marker.length) {
          if (src.startsWith(marker, j)) {
            const prev = src[j - 1];
            const post = src[j + marker.length];
            let valid = j > i + 2 && !wsChar(prev);
            if (valid && marker === '**') {
              // valid as-is
            }
            if (valid) { found = j; break; }
            j += marker.length;
          } else {
            j += 1;
          }
        }
        if (found !== -1) {
          spill();
          addTok(spans, src.slice(i + 2, found), marker === '**' ? 'bold' : 'strike');
          i = found + 2;
          continue;
        }
      }
      buf += c;
      i += 1;
      continue;
    }
    if (c === '*') {
      const nextCh = src[i + 1];
      const canOpen = nextCh !== undefined && !wsChar(nextCh) && nextCh !== '*';
      if (canOpen) {
        let found = -1;
        for (let j = i + 1; j < src.length; j++) {
          if (src[j] === '*') {
            const prev = src[j - 1];
            const post = src[j + 1];
            const valid = j > i + 1 && !wsChar(prev) && post !== '*' && prev !== '*';
            if (valid) { found = j; break; }
          }
        }
        if (found !== -1) {
          spill();
          addTok(spans, src.slice(i + 1, found), 'italic');
          i = found + 1;
          continue;
        }
      }
      buf += c;
      i += 1;
      continue;
    }
    if (c === '`') {
      let j = i + 1;
      while (j < src.length && src[j] !== '`' && src[j] !== '\n') j++;
      if (j < src.length && src[j] === '`' && j > i + 1) {
        spill();
        addTok(spans, src.slice(i + 1, j), 'code');
        i = j + 1;
        continue;
      }
      buf += c;
      i += 1;
      continue;
    }
    if (c === '[') {
      const mid = src.indexOf('](', i + 1);
      const nl = src.indexOf('\n', i + 1);
      if (mid !== -1 && (nl === -1 || mid < nl) && mid > i + 1) {
        const close = src.indexOf(')', mid + 2);
        const nl2 = src.indexOf('\n', mid + 2);
        if (close !== -1 && (nl2 === -1 || close < nl2) && close > mid + 2) {
          spill();
          addTok(spans, src.slice(i + 1, mid), 'link');
          addTok(spans, ' (', 'plain');
          addTok(spans, src.slice(mid + 2, close), 'url');
          addTok(spans, ')', 'plain');
          i = close + 1;
          continue;
        }
      }
      buf += c;
      i += 1;
      continue;
    }
    if (c === '<' && src[i + 1] === '@') {
      const m = /^<@!?([A-Za-z0-9_-]{1,8})>/.exec(src.substring(i, i + 16));
      if (m && userMap.has(m[1])) {
        spill();
        addTok(spans, '@' + userMap.get(m[1]).handle, 'mention');
        i += m[0].length;
        continue;
      }
      buf += c;
      i += 1;
      continue;
    }
    if (c === '<' && src[i + 1] === '#') {
      const m = /^<#([a-z0-9_-]{1,32})>/.exec(src.substring(i, i + 40));
      if (m && channelMap.has(m[1])) {
        spill();
        addTok(spans, '#' + m[1], 'channel');
        i += m[0].length;
        continue;
      }
      buf += c;
      i += 1;
      continue;
    }
    buf += c;
    i += 1;
  }
  spill();
  return spans;
}

const KW = {
  js: ['const', 'let', 'var', 'function', 'return', 'if', 'else', 'for', 'while', 'of', 'in', 'new', 'class', 'import', 'from', 'export', 'default', 'async', 'await', 'try', 'catch', 'throw', 'typeof', 'null', 'undefined', 'true', 'false'],
  py: ['def', 'return', 'if', 'elif', 'else', 'for', 'while', 'in', 'import', 'from', 'as', 'class', 'with', 'try', 'except', 'raise', 'pass', 'None', 'True', 'False', 'lambda', 'yield', 'async', 'await', 'not', 'and', 'or'],
  rust: ['fn', 'let', 'mut', 'pub', 'struct', 'enum', 'impl', 'trait', 'for', 'in', 'if', 'else', 'match', 'return', 'use', 'crate', 'mod', 'self', 'Self', 'Some', 'None', 'Ok', 'Err', 'async', 'await', 'where', 'loop', 'while'],
  sh: ['if', 'then', 'else', 'fi', 'for', 'do', 'done', 'case', 'esac', 'function', 'echo', 'export', 'local', 'return', 'set'],
  json: ['true', 'false', 'null'],
  txt: [],
};
const KW_SETS = {};
for (const k of Object.keys(KW)) KW_SETS[k] = new Set(KW[k]);

function scanCode(line, lang) {
  const tokens = [];
  const keywords = KW_SETS[lang] || KW_SETS.txt;
  const commentMark = lang === 'py' || lang === 'sh' ? '#' : lang === 'txt' ? '' : '//';
  let i = 0;
  while (i < line.length) {
    const c = line[i];
    if (commentMark !== '' && line.startsWith(commentMark, i)) {
      addTok(tokens, line.substring(i), 'code_cmt');
      break;
    }
    if (c === '"' || c === "'" || c === '`') {
      let j = i + 1;
      while (j < line.length) {
        if (line[j] === '\\') { j += 2; continue; }
        if (line[j] === c) { j += 1; break; }
        j += 1;
      }
      const stop = Math.min(j, line.length);
      addTok(tokens, line.substring(i, stop), 'code_str');
      i = stop;
      continue;
    }
    if (c >= '0' && c <= '9') {
      let j = i + 1;
      while (j < line.length && line[j] >= '0' && line[j] <= '9') j += 1;
      if (line[j] === '.' && j + 1 < line.length && line[j + 1] >= '0' && line[j + 1] <= '9') {
        j += 1;
        while (j < line.length && line[j] >= '0' && line[j] <= '9') j += 1;
      }
      addTok(tokens, line.substring(i, j), 'code_num');
      i = j;
      continue;
    }
    if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || c === '_' || c === '$') {
      let j = i + 1;
      while (j < line.length) {
        const d = line[j];
        if ((d >= 'a' && d <= 'z') || (d >= 'A' && d <= 'Z') || (d >= '0' && d <= '9') || d === '_' || d === '$') j += 1;
        else break;
      }
      const word = line.substring(i, j);
      addTok(tokens, word, keywords.has(word) ? 'code_kw' : 'code_ident');
      i = j;
      continue;
    }
    if (c === ' ' || c === '\t') {
      let j = i + 1;
      while (j < line.length && (line[j] === ' ' || line[j] === '\t')) j += 1;
      addTok(tokens, line.substring(i, j), 'code_ws');
      i = j;
      continue;
    }
    addTok(tokens, c, 'code_punct');
    i += 1;
  }
  return tokens;
}

// ---------- independent word wrapper ----------
function refWrap(spans, width) {
  const out = [];
  let row = '';
  let used = 0;
  const endRow = () => { out.push(row); row = ''; used = 0; };
  for (const span of spans) {
    const text = span.t;
    let pos = 0;
    while (pos < text.length) {
      const ch = text[pos];
      if (ch === '\n') {
        endRow();
        pos += 1;
        continue;
      }
      if (ch === ' ') {
        let q = pos;
        while (q < text.length && text[q] === ' ') q += 1;
        const count = q - pos;
        if (used > 0) {
          if (used + count <= width) {
            row += ' '.repeat(count);
            used += count;
          } else {
            endRow();
          }
        }
        pos = q;
      } else {
        let q = pos;
        while (q < text.length && text[q] !== '\n' && text[q] !== ' ') q += 1;
        const word = text.slice(pos, q);
        const w = refStrWidth(word);
        if (used > 0 && used + w > width) endRow();
        for (const wc of word) {
          const cw = refCpWidth(wc.codePointAt(0));
          if (used + cw > width) endRow();
          row += wc;
          used += cw;
        }
        pos = q;
      }
    }
  }
  if (row !== '' || out.length === 0) out.push(row);
  return out;
}

// ---------- independent per-message rendering ----------
function fnv(str) {
  let h = 2166136261;
  for (let i = 0; i < str.length; i++) {
    h = (h ^ str.charCodeAt(i)) >>> 0;
    h = Math.imul(h, 16777619) >>> 0;
  }
  return h >>> 0;
}

function bytesLabel(n) {
  if (n < 1024) return `${n} B`;
  const names = ['KiB', 'MiB', 'GiB', 'TiB'];
  let value = n / 1024;
  let k = 0;
  while (value >= 1024 && k < 3) { value = value / 1024; k += 1; }
  return value.toFixed(1) + ' ' + names[k];
}

function clock(ts) {
  const dt = new Date(ts);
  return `${String(dt.getUTCHours()).padStart(2, '0')}:${String(dt.getUTCMinutes()).padStart(2, '0')}`;
}

function buildBodyRef(msg, userMap, channelMap) {
  const blocks = [];
  if (msg.kind === 'code') {
    if (typeof msg.text === 'string' && msg.text.length > 0) {
      blocks.push({ type: 'text', spans: scanInline(msg.text, userMap, channelMap) });
    }
    const lines = msg.code.source.split('\n').map((line) => scanCode(line, msg.code.lang));
    blocks.push({ type: 'code', lang: msg.code.lang, lines });
  } else if (typeof msg.text === 'string' && msg.text.length > 0) {
    blocks.push({ type: 'text', spans: scanInline(msg.text, userMap, channelMap) });
  }
  let tokens = 0;
  let mentions = 0;
  let codeLines = 0;
  for (const b of blocks) {
    if (b.type === 'text') {
      tokens += b.spans.length;
      for (const s of b.spans) if (s.s === 'mention') mentions += 1;
    } else {
      codeLines += b.lines.length;
      for (const ln of b.lines) tokens += ln.length;
    }
  }
  return { blocks, tokens, mentions, codeLines };
}

function textOfRef(body) {
  let out = '';
  for (const b of body.blocks) {
    if (b.type !== 'text') continue;
    for (const s of b.spans) out += s.t;
  }
  return out;
}

function previewOfRef(msg, body) {
  let raw;
  if (msg.kind === 'code') raw = msg.text && msg.text.length > 0 ? textOfRef(body) : `code(${msg.code.lang}): ${msg.code.source.split('\n')[0]}`;
  else if (msg.kind === 'embed') raw = msg.embed.title + (msg.embed.description ? ` — ${msg.embed.description}` : '');
  else if (msg.kind === 'attachment') raw = msg.text && msg.text.length > 0 ? textOfRef(body) : msg.attachments[0].name;
  else raw = textOfRef(body);
  return raw.replace(/\s+/g, ' ').trim();
}

function renderOneRef(msg, ctx) {
  const { userMap, channelMap, replyLine } = ctx;
  const body = buildBodyRef(msg, userMap, channelMap);
  const rows = [];
  if (replyLine !== null) rows.push(...refWrap([{ t: replyLine, s: 'reply' }], REF_WRAP));
  const user = userMap.get(msg.author);
  let head = `${clock(msg.ts)} @${user.handle}`;
  if (user.bot) head += ' [BOT]';
  if (msg.flags && msg.flags.edited) head += ' [edited]';
  if (msg.flags && msg.flags.pinned) head += ' [pinned]';
  rows.push(head);
  for (const b of body.blocks) {
    if (b.type === 'text') {
      rows.push(...refWrap(b.spans, REF_WRAP));
    } else {
      rows.push(`┌─ code:${b.lang} (${b.lines.length} lines)`);
      for (let ln = 0; ln < b.lines.length; ln++) {
        const gutter = `▏${String(ln + 1).padStart(3, ' ')} `;
        rows.push(...refWrap([{ t: gutter, s: 'code_gutter' }, ...b.lines[ln]], REF_WRAP));
      }
      rows.push('└─ end code');
    }
  }
  if (msg.embed) {
    const e = msg.embed;
    rows.push(...refWrap([{ t: `╭─ embed: ${e.title}`, s: 'embed_title' }], REF_WRAP));
    if (e.description) rows.push(...refWrap([{ t: e.description, s: 'embed_desc' }], REF_WRAP));
    if (e.fields) {
      for (const f of e.fields) {
        rows.push(...refWrap([
          { t: `│ ${f.name}: `, s: 'embed_field' },
          { t: f.value, s: 'embed_value' },
        ], REF_WRAP));
      }
    }
    rows.push(...refWrap([{ t: e.footer ? `╰─ ${e.footer}` : '╰─', s: 'embed_footer' }], REF_WRAP));
  }
  if (msg.attachments) {
    for (const a of msg.attachments) {
      const first = `📎 ${a.name} (${bytesLabel(a.size)}, ${a.mime})`;
      const digest = fnv(a.name).toString(16).padStart(8, '0');
      let second;
      if (a.mime.startsWith('image/')) {
        second = `▦ preview ${a.width}x${a.height} [${digest}]`;
      } else {
        const dot = a.name.lastIndexOf('.');
        let ext = 'file';
        if (dot > 0) {
          const cleaned = a.name.slice(dot + 1).toLowerCase().replace(/[^a-z0-9]/g, '').slice(0, 8);
          ext = cleaned || 'file';
        }
        second = `▤ ${ext} preview [${digest}]`;
      }
      rows.push(...refWrap([{ t: first, s: 'attachment' }], REF_WRAP));
      rows.push(...refWrap([{ t: second, s: 'attachment_preview' }], REF_WRAP));
    }
  }
  if (msg.reactions) {
    const keys = Object.keys(msg.reactions).sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    if (keys.length > 0) {
      const line = keys.map((k) => `[${k} ${msg.reactions[k]}]`).join(' ');
      rows.push(...refWrap([{ t: line, s: 'reaction' }], REF_WRAP));
    }
  }
  const rkeys = msg.reactions ? Object.keys(msg.reactions) : [];
  let reactionTotal = 0;
  for (const k of rkeys) reactionTotal += msg.reactions[k];
  const counts = {
    codeLines: body.codeLines,
    tokens: body.tokens,
    embeds: msg.embed ? 1 : 0,
    attachments: msg.attachments ? msg.attachments.length : 0,
    reactionTypes: rkeys.length,
    reactionTotal,
    replies: msg.reply_to !== undefined ? 1 : 0,
    mentions: body.mentions,
  };
  return { rows, counts, preview: previewOfRef(msg, body) };
}

export function createReference(corpusDir) {
  const channels = JSON.parse(fs.readFileSync(path.join(corpusDir, 'channels.json'), 'utf8'));
  const users = JSON.parse(fs.readFileSync(path.join(corpusDir, 'users.json'), 'utf8'));
  const userMap = new Map(users.map((u) => [u.id, u]));
  const channelMap = new Map(channels.map((c) => [c.id, c]));
  const stores = new Map();
  for (const c of channels) stores.set(c.id, { rows: [], rowStarts: [0], msgCounts: [], previews: new Map(), handles: new Map() });
  const raw = fs.readFileSync(path.join(corpusDir, 'messages.jsonl'), 'utf8');
  const lines = raw.split('\n');
  if (lines[lines.length - 1] === '') lines.pop();
  for (const line of lines) {
    const msg = JSON.parse(line);
    const store = stores.get(msg.channel);
    if (!store) throw new Error(`reference: unknown channel ${msg.channel}`);
    let replyLine = null;
    if (msg.reply_to !== undefined) {
      if (!store.previews.has(msg.reply_to)) throw new Error(`reference: reply target ${msg.reply_to} not earlier in ${msg.channel}`);
      const handle = store.handles.get(msg.reply_to);
      const snippet = refCut(store.previews.get(msg.reply_to), REF_SNIPPET).text;
      replyLine = `↳ @${handle}: "${snippet}"`;
    }
    const r = renderOneRef(msg, { userMap, channelMap, replyLine });
    for (const row of r.rows) store.rows.push(row);
    store.rowStarts.push(store.rows.length);
    store.msgCounts.push(r.counts);
    store.previews.set(msg.id, r.preview);
    store.handles.set(msg.id, userMap.get(msg.author).handle);
  }

  function renderViewport(channel, scrollLine, rows, cols) {
    const store = stores.get(channel);
    if (!store) throw new Error(`reference: unknown channel ${channel}`);
    const totalRows = store.rows.length;
    if (!Number.isInteger(scrollLine) || scrollLine < 0 || scrollLine >= totalRows) throw new RangeError('reference: bad scrollLine');
    if (!Number.isInteger(rows) || rows < 1 || rows > 200) throw new RangeError('reference: bad rows');
    if (!Number.isInteger(cols) || cols < 8) throw new RangeError('reference: bad cols');
    const end = Math.min(totalRows, scrollLine + rows) - 1;
    const visible = store.rows.slice(scrollLine, end + 1);
    const clipped = visible.map((r) => refCut(r, cols));
    const text = clipped.map((c) => c.text).join('\n');
    let clippedRows = 0;
    let maxRowCells = 0;
    for (const c of clipped) {
      if (c.clipped) clippedRows += 1;
      if (c.cells > maxRowCells) maxRowCells = c.cells;
    }
    const n = store.msgCounts.length;
    const total = { codeLines: 0, tokens: 0, embeds: 0, attachments: 0, reactionTypes: 0, reactionTotal: 0, replies: 0, mentions: 0 };
    for (let i = 0; i < n; i++) {
      const mStart = store.rowStarts[i];
      const mEnd = store.rowStarts[i + 1] - 1;
      if (mEnd < scrollLine) continue;
      if (mStart > end) break;
      const c = store.msgCounts[i];
      total.codeLines += c.codeLines;
      total.tokens += c.tokens;
      total.embeds += c.embeds;
      total.attachments += c.attachments;
      total.reactionTypes += c.reactionTypes;
      total.reactionTotal += c.reactionTotal;
      total.replies += c.replies;
      total.mentions += c.mentions;
    }
    const metrics = {
      channel,
      scrollLine,
      rows: clipped.length,
      cols,
      totalRows,
      channelMessages: n,
      firstLine: scrollLine,
      lastLine: scrollLine + clipped.length - 1,
      clippedRows,
      maxRowCells,
      textChars: Array.from(text).length,
      textBytes: Buffer.byteLength(text, 'utf8'),
      digest: createHash('sha256').update(text, 'utf8').digest('hex'),
      counts: total,
    };
    return { text, metrics };
  }

  function channelInfo() {
    const out = [];
    for (const [id, s] of stores) out.push({ id, messages: s.msgCounts.length, totalRows: s.rows.length });
    return out;
  }

  return { variant: 'reference', channelIds: channels.map((c) => c.id), renderViewport, channelInfo };
}
