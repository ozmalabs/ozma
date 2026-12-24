// Structural validation for synthetic Discord-like records. Both hosts call this before
// ingesting a message; the optimized host also calls it when lazily reading a record.
import { fail } from './errors.mjs';

export const CHANNEL_ID_RE = /^[a-z0-9_-]{1,32}$/;
export const MESSAGE_ID_RE = /^[A-Za-z0-9_-]{1,8}$/;
export const KINDS = ['plain', 'markdown', 'code', 'embed', 'attachment'];
export const CODE_LANGS = ['js', 'py', 'rust', 'sh', 'json', 'txt'];
export const MAX_ROWS = 200;
export const MIN_COLS = 8;
export const MAX_COLS = 400;
export const MAX_ROWS_REQUEST = 200;
export const MAX_TEXT = 20000;
export const MAX_SOURCE = 12000;
export const MAX_CODE_LINES = 60;

const MSG_KEYS = new Set([
  'id', 'channel', 'ts', 'author', 'kind', 'text', 'code', 'embed',
  'attachments', 'reply_to', 'reactions', 'flags',
]);
const BAD_CTRL = /[\u0000-\u0008\u000b-\u001f\u007f]/;
const CONTROL_OR_CR = /[\u0000-\u0008\u000a-\u001f\u007f\r]/;

function isPlainObject(v) {
  return v !== null && typeof v === 'object' && !Array.isArray(v);
}

function checkKeys(obj, allowed, where) {
  for (const k of Object.keys(obj)) {
    if (!allowed.has(k)) fail('INVALID_MESSAGE', `unexpected field "${k}" in ${where}`);
  }
}

export function validateChannelId(id) {
  if (typeof id !== 'string' || !CHANNEL_ID_RE.test(id)) fail('INVALID_CHANNEL', `invalid channel id: ${String(id)}`);
}

export function validateTextString(v, where, maxLen, allowEmpty, allowNewline = true) {
  if (typeof v !== 'string') fail('INVALID_MESSAGE', `${where} must be a string`);
  if (!allowEmpty && v.length === 0) fail('INVALID_MESSAGE', `${where} must be non-empty`);
  if (v.length > maxLen) fail('INVALID_MESSAGE', `${where} exceeds ${maxLen} chars`);
  if (BAD_CTRL.test(v)) fail('INVALID_MESSAGE', `${where} contains forbidden control characters`);
  if (v.includes('\r')) fail('INVALID_MESSAGE', `${where} contains CR`);
  if (!allowNewline && v.includes('\n')) fail('INVALID_MESSAGE', `${where} must be a single line`);
  return v;
}

export function validateMessage(msg, meta) {
  if (!isPlainObject(msg)) fail('INVALID_MESSAGE', 'message must be an object');
  checkKeys(msg, MSG_KEYS, 'message');
  if (typeof msg.id !== 'string' || !MESSAGE_ID_RE.test(msg.id)) fail('INVALID_MESSAGE', 'invalid message id');
  if (typeof msg.channel !== 'string' || !CHANNEL_ID_RE.test(msg.channel)) fail('INVALID_MESSAGE', 'invalid channel');
  if (!meta.channelMap.has(msg.channel)) fail('UNKNOWN_CHANNEL', `unknown channel ${msg.channel}`);
  if (typeof msg.author !== 'string' || !meta.userMap.has(msg.author)) fail('INVALID_MESSAGE', `unknown author ${String(msg.author)}`);
  if (!Number.isInteger(msg.ts) || msg.ts < 0 || msg.ts > 4102444800000) fail('INVALID_MESSAGE', 'invalid ts');
  if (!KINDS.includes(msg.kind)) fail('INVALID_MESSAGE', `invalid kind ${String(msg.kind)}`);

  const hasText = Object.prototype.hasOwnProperty.call(msg, 'text');
  if (hasText) validateTextString(msg.text, 'text', MAX_TEXT, msg.kind === 'code' || msg.kind === 'embed' || msg.kind === 'attachment');
  if ((msg.kind === 'plain' || msg.kind === 'markdown') && !hasText) fail('INVALID_MESSAGE', `kind ${msg.kind} requires text`);

  if (msg.kind === 'code') {
    if (!isPlainObject(msg.code)) fail('INVALID_MESSAGE', 'kind code requires code object');
    checkKeys(msg.code, new Set(['lang', 'source']), 'code');
    if (!CODE_LANGS.includes(msg.code.lang)) fail('INVALID_MESSAGE', `invalid code lang ${String(msg.code.lang)}`);
    validateTextString(msg.code.source, 'code.source', MAX_SOURCE, false);
    const lines = msg.code.source.split('\n');
    if (lines.length > MAX_CODE_LINES) fail('INVALID_MESSAGE', `code block has ${lines.length} lines (max ${MAX_CODE_LINES})`);
  } else if (Object.prototype.hasOwnProperty.call(msg, 'code')) {
    fail('INVALID_MESSAGE', 'code object only allowed for kind code');
  }

  if (msg.kind === 'embed') {
    if (!isPlainObject(msg.embed)) fail('INVALID_MESSAGE', 'kind embed requires embed object');
    const e = msg.embed;
    checkKeys(e, new Set(['title', 'description', 'fields', 'footer']), 'embed');
    validateTextString(e.title, 'embed.title', 200, false, false);
    if (e.description !== undefined) validateTextString(e.description, 'embed.description', 2000, true);
    if (e.fields !== undefined) {
      if (!Array.isArray(e.fields) || e.fields.length > 6) fail('INVALID_MESSAGE', 'embed.fields must be an array of <= 6');
      for (let i = 0; i < e.fields.length; i++) {
        const f = e.fields[i];
        if (!isPlainObject(f)) fail('INVALID_MESSAGE', 'embed field must be an object');
        checkKeys(f, new Set(['name', 'value']), 'embed field');
        validateTextString(f.name, 'embed field name', 80, false, false);
        validateTextString(f.value, 'embed field value', 500, true);
      }
    }
    if (e.footer !== undefined) validateTextString(e.footer, 'embed.footer', 200, true, false);
  } else if (Object.prototype.hasOwnProperty.call(msg, 'embed')) {
    fail('INVALID_MESSAGE', 'embed object only allowed for kind embed');
  }

  if (Object.prototype.hasOwnProperty.call(msg, 'attachments')) {
    const list = msg.attachments;
    if (!Array.isArray(list) || list.length < 1 || list.length > 3) fail('INVALID_MESSAGE', 'attachments must be 1..3 items');
    for (let i = 0; i < list.length; i++) {
      const a = list[i];
      if (!isPlainObject(a)) fail('INVALID_MESSAGE', 'attachment must be an object');
      checkKeys(a, new Set(['name', 'mime', 'size', 'width', 'height']), 'attachment');
      validateTextString(a.name, 'attachment.name', 120, false, false);
      if (a.name.includes('/') || a.name.includes('\\')) fail('INVALID_MESSAGE', 'attachment name contains path separator');
      if (typeof a.mime !== 'string' || !/^[a-z]+\/[a-z0-9.+-]+$/.test(a.mime)) fail('INVALID_MESSAGE', 'invalid attachment mime');
      if (!Number.isInteger(a.size) || a.size < 0 || a.size > 1099511627776) fail('INVALID_MESSAGE', 'invalid attachment size');
      const isImg = a.mime.startsWith('image/');
      if (isImg) {
        if (!Number.isInteger(a.width) || a.width < 1 || a.width > 20000 || !Number.isInteger(a.height) || a.height < 1 || a.height > 20000) {
          fail('INVALID_MESSAGE', 'image attachment requires width/height');
        }
      } else if (a.width !== undefined || a.height !== undefined) {
        fail('INVALID_MESSAGE', 'non-image attachment must not have width/height');
      }
    }
  }
  if (msg.kind === 'attachment' && !Object.prototype.hasOwnProperty.call(msg, 'attachments')) {
    fail('INVALID_MESSAGE', 'kind attachment requires attachments');
  }

  if (Object.prototype.hasOwnProperty.call(msg, 'reply_to')) {
    if (typeof msg.reply_to !== 'string' || !MESSAGE_ID_RE.test(msg.reply_to)) fail('INVALID_MESSAGE', 'invalid reply_to');
    if (msg.reply_to === msg.id) fail('INVALID_MESSAGE', 'message cannot reply to itself');
  }

  if (Object.prototype.hasOwnProperty.call(msg, 'reactions')) {
    const r = msg.reactions;
    if (!isPlainObject(r)) fail('INVALID_MESSAGE', 'reactions must be an object');
    const keys = Object.keys(r);
    if (keys.length < 1 || keys.length > 8) fail('INVALID_MESSAGE', 'reactions must have 1..8 entries');
    for (const k of keys) {
      if (k.length === 0 || k.length > 24 || BAD_CTRL.test(k)) fail('INVALID_MESSAGE', 'invalid reaction key');
      if (!Number.isInteger(r[k]) || r[k] < 1 || r[k] > 100000) fail('INVALID_MESSAGE', 'invalid reaction count');
    }
  }

  if (Object.prototype.hasOwnProperty.call(msg, 'flags')) {
    const f = msg.flags;
    if (!isPlainObject(f)) fail('INVALID_MESSAGE', 'flags must be an object');
    checkKeys(f, new Set(['edited', 'pinned']), 'flags');
    if (f.edited !== undefined && typeof f.edited !== 'boolean') fail('INVALID_MESSAGE', 'flags.edited must be boolean');
    if (f.pinned !== undefined && typeof f.pinned !== 'boolean') fail('INVALID_MESSAGE', 'flags.pinned must be boolean');
  }
  return msg;
}

export function validateViewportArgs(scrollLine, rows, cols) {
  if (!Number.isInteger(scrollLine)) fail('INVALID_ARGUMENT', 'scrollLine must be an integer');
  if (!Number.isInteger(rows) || rows < 1 || rows > MAX_ROWS_REQUEST) fail('INVALID_ARGUMENT', `rows must be an integer in 1..${MAX_ROWS_REQUEST}`);
  if (!Number.isInteger(cols) || cols < MIN_COLS || cols > MAX_COLS) fail('INVALID_ARGUMENT', `cols must be an integer in ${MIN_COLS}..${MAX_COLS}`);
}
