#!/usr/bin/env node
// Owned deterministic JS-host experiment for F1/F7 retained-memory attribution.
// This is not Claude Code, GitHub Copilot, or their installed runtimes.
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';

const SCHEMA = 'ozma.claude_bench.acquire.attribution.host/1';
const CASES = [
  'raw_strings',
  'parsed_messages',
  'token_arrays',
  'layout_rows',
  'viewport_only',
];
const BODIES = ['plain_text', 'code_block', 'tool_result_json'];
const ALLOC_REPS = ['raw_string', 'message_objects', 'token_arrays', 'layout_rows'];
const TOKENS_PER_GENERATED_CODE_LINE = 17;
let bunJsc = null;
if (typeof Bun !== 'undefined') {
  try {
    bunJsc = await import('bun:jsc');
  } catch {
    bunJsc = null;
  }
}
const KEYWORDS = new Set([
  'const', 'let', 'var', 'function', 'return', 'if', 'else', 'for', 'while',
  'true', 'false', 'null', 'new', 'with', 'of', 'in', 'typeof', 'class',
  'import', 'export', 'from', 'async', 'await',
]);

function parseArgs(argv) {
  const args = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (!arg.startsWith('--')) throw new Error(`unexpected argument: ${arg}`);
    const key = arg.slice(2);
    const next = argv[i + 1];
    if (next === undefined || next.startsWith('--')) {
      args[key] = true;
    } else {
      args[key] = next;
      i++;
    }
  }
  return args;
}

function intArg(value, fallback, name) {
  if (value === undefined) return fallback;
  const parsed = Number(value);
  if (!Number.isInteger(parsed) || parsed < 0) {
    throw new Error(`invalid integer for --${name}: ${value}`);
  }
  return parsed;
}

function pad4(n) {
  return String(n).padStart(4, '0');
}

function makePrompt(turn) {
  return `CTXMARK_${pad4(turn)} generate a sample`;
}

// Same response shape as acquire/terminal.py (including empty-body turn 0).
function makeResponse(turn, lines) {
  const end = `ENDREPLY${pad4(turn)}`;
  if (turn === 0) return end;
  const parts = new Array(lines);
  for (let j = 0; j < lines; j++) {
    parts[j] = `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  return '```ts\n' + parts.join('') + '```\n' + end;
}

function sha256String(text) {
  return createHash('sha256').update(text, 'utf8').digest('hex');
}

function utf8Bytes(text) {
  return Buffer.byteLength(text, 'utf8');
}

function assertEqual(actual, expected, what) {
  if (actual !== expected) {
    throw new Error(`${what}: got ${String(actual)}, expected ${String(expected)}`);
  }
}

function countLines(text) {
  let lines = 1;
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10) lines++;
  }
  return lines;
}

// Count physical lines, fenced code blocks and code lines directly from text.
function scanResponseCounts(text) {
  let lineStart = 0;
  let lines = 0;
  let codeBlocks = 0;
  let codeLines = 0;
  let inFence = false;
  while (lineStart <= text.length) {
    let end = text.indexOf('\n', lineStart);
    if (end === -1) end = text.length;
    lines++;
    const len = end - lineStart;
    const startsFence =
      len >= 3 &&
      text.charCodeAt(lineStart) === 96 &&
      text.charCodeAt(lineStart + 1) === 96 &&
      text.charCodeAt(lineStart + 2) === 96;
    if (startsFence) {
      const line = text.slice(lineStart, end);
      if (line === '```ts') {
        codeBlocks++;
        inFence = true;
      } else if (line === '```') {
        if (!inFence) throw new Error('unexpected closing fence');
        inFence = false;
      }
    } else if (inFence) {
      codeLines++;
    }
    if (end === text.length) break;
    lineStart = end + 1;
  }
  if (inFence) throw new Error('unterminated code fence');
  return { lines, codeBlocks, codeLines };
}

function wrapSegments(line, width) {
  if (line.length <= width) return [line];
  const segments = [];
  let pos = 0;
  while (pos < line.length) {
    let end = Math.min(pos + width, line.length);
    if (end < line.length) {
      const code = line.charCodeAt(end - 1);
      if (code >= 0xd800 && code <= 0xdbff) end++;
    }
    segments.push(line.slice(pos, end));
    pos = end;
  }
  return segments;
}

function kindForResponseLine(index, totalLines, turn) {
  if (turn === 0) return 'text';
  if (index === 0) return 'fence';
  if (index === totalLines - 1) return 'text';
  if (index === totalLines - 2) return 'fence';
  return 'code';
}

function layoutTurn(prompt, response, width, turn) {
  const rows = [];
  let logicalLine = 0;
  for (const line of prompt.split('\n')) {
    const segments = wrapSegments(line, width);
    for (let s = 0; s < segments.length; s++) {
      rows.push({
        text: segments[s],
        kind: 'prompt',
        wrap: s > 0,
        line: logicalLine,
        col: s * width,
      });
    }
    logicalLine++;
  }
  const responseLines = response.split('\n');
  for (let idx = 0; idx < responseLines.length; idx++) {
    const segments = wrapSegments(responseLines[idx], width);
    const kind = kindForResponseLine(idx, responseLines.length, turn);
    for (let s = 0; s < segments.length; s++) {
      rows.push({
        text: segments[s],
        kind,
        wrap: s > 0,
        line: logicalLine,
        col: s * width,
      });
    }
    logicalLine++;
  }
  return rows;
}

function logicalLinesFromRows(rows) {
  const lines = [];
  let current = null;
  for (const row of rows) {
    if (!row.wrap) {
      if (current !== null) lines.push(current);
      current = row.text;
    } else {
      if (current === null) throw new Error('continuation row without logical start');
      current += row.text;
    }
  }
  if (current !== null) lines.push(current);
  return lines;
}

function rowsDigest(rows) {
  const hash = createHash('sha256');
  hash.update('viewport-rows-v1\n');
  for (const row of rows) {
    hash.update(`${row.kind}|${row.wrap ? 1 : 0}|${row.text}\n`);
  }
  return hash.digest('hex');
}

// Transient tail layout used for viewport parity in cases that retain a different
// representation. The main workload always has >= viewport lines per reply.
function tailViewportRows(prompt, response, width, viewportHeight, turn) {
  const responseLines = response.split('\n');
  const total = responseLines.length;
  const rows = [];
  for (let idx = total - 1; idx >= 0 && rows.length < viewportHeight; idx--) {
    const segments = wrapSegments(responseLines[idx], width);
    const kind = kindForResponseLine(idx, total, turn);
    for (let s = segments.length - 1; s >= 0; s--) {
      rows.push({ text: segments[s], kind, wrap: s > 0 });
    }
  }
  if (rows.length < viewportHeight) {
    const promptLines = prompt.split('\n');
    for (let idx = promptLines.length - 1; idx >= 0 && rows.length < viewportHeight; idx--) {
      const segments = wrapSegments(promptLines[idx], width);
      for (let s = segments.length - 1; s >= 0; s--) {
        rows.push({ text: segments[s], kind: 'prompt', wrap: s > 0 });
      }
    }
  }
  rows.reverse();
  if (rows.length > viewportHeight) {
    rows.splice(0, rows.length - viewportHeight);
  }
  return rows;
}

function verifyTurnRows(rows, prompt, response, ref) {
  const logical = logicalLinesFromRows(rows);
  const promptLines = countLines(prompt);
  assertEqual(logical.length, promptLines + ref.responseLines, `turn ${ref.turn} layout logical line count`);
  const chunkDigest = createHash('sha256');
  let chunkBytes = 0;
  for (const line of logical) {
    chunkDigest.update(line, 'utf8');
    chunkDigest.update('\n');
    chunkBytes += utf8Bytes(line) + 1;
  }
  assertEqual(chunkDigest.digest('hex'), ref.turnChunkDigest, `turn ${ref.turn} layout chunk digest`);
  assertEqual(chunkBytes, ref.turnChunkBytes, `turn ${ref.turn} layout chunk bytes`);
  const responseLines = logical.slice(promptLines);
  const reconstructedResponse = responseLines.join('\n');
  assertEqual(sha256String(reconstructedResponse), ref.responseDigest, `turn ${ref.turn} layout response digest`);
  // Verify against the input response too, so a stale parser cannot self-agree.
  assertEqual(reconstructedResponse.length, response.length, `turn ${ref.turn} layout response length`);
  let codeBlocks = 0;
  let codeLines = 0;
  for (const row of rows) {
    if (row.wrap) continue;
    if (row.kind === 'fence' && row.text === '```ts') codeBlocks++;
    else if (row.kind === 'code') codeLines++;
  }
  assertEqual(codeBlocks, ref.codeBlocks, `turn ${ref.turn} layout code blocks`);
  assertEqual(codeLines, ref.codeLines, `turn ${ref.turn} layout code lines`);
  return logical.length;
}

// ---------------------------------------------------------------------------
// Representations for the 650-turn retention experiment
// ---------------------------------------------------------------------------

function createRawStringsCase() {
  const chunks = [];
  return {
    name: 'raw_strings',
    update(turn, prompt, response, ref) {
      chunks.push(prompt, response);
      const storedPrompt = chunks[chunks.length - 2];
      const storedResponse = chunks[chunks.length - 1];
      if (storedPrompt !== prompt || storedResponse !== response) {
        throw new Error(`turn ${turn} raw string concatenation parity`);
      }
      assertEqual(sha256String(storedResponse), ref.responseDigest, `turn ${turn} raw digest`);
      assertEqual(utf8Bytes(storedResponse), ref.responseBytes, `turn ${turn} raw bytes`);
      const counts = scanResponseCounts(storedResponse);
      assertEqual(counts.lines, ref.responseLines, `turn ${turn} raw line count`);
      assertEqual(counts.codeBlocks, ref.codeBlocks, `turn ${turn} raw code blocks`);
      assertEqual(counts.codeLines, ref.codeLines, `turn ${turn} raw code lines`);
      return null;
    },
    retained() {
      return { chunks: chunks.length, raw_strings: chunks.length };
    },
    finalize(streamDigest, streamBytes) {
      const hash = createHash('sha256');
      let bytes = 0;
      for (let i = 0; i < chunks.length; i += 2) {
        const prompt = chunks[i];
        const response = chunks[i + 1];
        hash.update(prompt, 'utf8');
        hash.update('\n');
        hash.update(response, 'utf8');
        hash.update('\n');
        bytes += utf8Bytes(prompt) + 1 + utf8Bytes(response) + 1;
      }
      const digest = hash.digest('hex');
      assertEqual(digest, streamDigest, 'raw retained transcript digest');
      assertEqual(bytes, streamBytes, 'raw retained transcript bytes');
      return {
        transcript_digest: digest,
        transcript_bytes: bytes,
        reconstruction_mode: 'retained',
      };
    },
  };
}

function parseResponseBlocks(response, turn) {
  if (turn === 0 || !response.startsWith('```ts\n')) {
    return {
      blocks: [{ type: 'text', text: response, lineCount: countLines(response) }],
    };
  }
  const closing = response.lastIndexOf('```\n');
  if (closing < 6) throw new Error(`turn ${turn}: malformed fenced response`);
  const codeText = response.slice(6, closing); // includes the final line newline
  const remainder = response.slice(closing + 4);
  const codeLineCount = codeText.endsWith('\n')
    ? codeText.slice(0, -1).split('\n').length
    : codeText.split('\n').length;
  return {
    blocks: [
      { type: 'code', lang: 'ts', text: codeText, lineCount: codeLineCount },
      { type: 'text', text: remainder, lineCount: countLines(remainder) },
    ],
  };
}

function responseFromBlocks(blocks) {
  let out = '';
  for (const block of blocks) {
    if (block.type === 'code') {
      out += '```' + (block.lang || '') + '\n' + block.text + '```\n';
    } else {
      out += block.text;
    }
  }
  return out;
}

function blocksLineCount(blocks) {
  if (blocks.length === 1 && blocks[0].type === 'text') return blocks[0].lineCount;
  let total = 0;
  for (const block of blocks) {
    if (block.type === 'code') total += 1 + block.lineCount + 1;
    else total += block.lineCount;
  }
  return total;
}

function createParsedMessagesCase() {
  const messages = [];
  let blockCount = 0;
  return {
    name: 'parsed_messages',
    update(turn, prompt, response, ref) {
      const { blocks } = parseResponseBlocks(response, turn);
      messages.push(
        { role: 'user', turn, content: [{ type: 'text', text: prompt }] },
        { role: 'assistant', turn, content: blocks },
      );
      blockCount += blocks.length;
      const rebuilt = responseFromBlocks(messages[messages.length - 1].content);
      assertEqual(sha256String(rebuilt), ref.responseDigest, `turn ${turn} parsed digest`);
      assertEqual(utf8Bytes(rebuilt), ref.responseBytes, `turn ${turn} parsed bytes`);
      const counts = scanResponseCounts(rebuilt);
      assertEqual(counts.lines, ref.responseLines, `turn ${turn} parsed line count`);
      assertEqual(counts.codeBlocks, ref.codeBlocks, `turn ${turn} parsed code blocks`);
      assertEqual(counts.codeLines, ref.codeLines, `turn ${turn} parsed code lines`);
      assertEqual(blocksLineCount(blocks), ref.responseLines, `turn ${turn} parsed block lines`);
      return null;
    },
    retained() {
      return { messages: messages.length, blocks: blockCount };
    },
    finalize(streamDigest, streamBytes) {
      const hash = createHash('sha256');
      let bytes = 0;
      for (let i = 0; i < messages.length; i += 2) {
        const user = messages[i];
        const assistant = messages[i + 1];
        const prompt = user.content[0].text;
        const response = responseFromBlocks(assistant.content);
        hash.update(prompt, 'utf8');
        hash.update('\n');
        hash.update(response, 'utf8');
        hash.update('\n');
        bytes += utf8Bytes(prompt) + 1 + utf8Bytes(response) + 1;
      }
      const digest = hash.digest('hex');
      assertEqual(digest, streamDigest, 'parsed retained transcript digest');
      assertEqual(bytes, streamBytes, 'parsed retained transcript bytes');
      return {
        transcript_digest: digest,
        transcript_bytes: bytes,
        reconstruction_mode: 'retained',
      };
    },
  };
}

function isIdentStart(code) {
  return (
    (code >= 65 && code <= 90) ||
    (code >= 97 && code <= 122) ||
    code === 95 ||
    code === 36
  );
}

function isIdentChar(code) {
  return isIdentStart(code) || (code >= 48 && code <= 57);
}

function isDigit(code) {
  return code >= 48 && code <= 57;
}

function isWhitespaceCode(code) {
  return code === 32 || code === 9 || code === 10 || code === 13;
}

// Highlight-token lexer for generated TypeScript; whitespace tokens are kept so
// the token arrays reconstruct the original text without a separate line copy.
function tokenizeCodeLine(line) {
  const tokens = [];
  let i = 0;
  const n = line.length;
  while (i < n) {
    const code = line.charCodeAt(i);
    if (isWhitespaceCode(code)) {
      let j = i + 1;
      while (j < n && isWhitespaceCode(line.charCodeAt(j))) j++;
      tokens.push({ k: 0, v: line.slice(i, j) });
      i = j;
    } else if (isIdentStart(code)) {
      let j = i + 1;
      while (j < n && isIdentChar(line.charCodeAt(j))) j++;
      const v = line.slice(i, j);
      tokens.push({ k: KEYWORDS.has(v) ? 1 : 2, v });
      i = j;
    } else if (isDigit(code)) {
      let j = i + 1;
      while (j < n && (isDigit(line.charCodeAt(j)) || line.charCodeAt(j) === 46)) j++;
      tokens.push({ k: 3, v: line.slice(i, j) });
      i = j;
    } else if (code === 34 || code === 39 || code === 96) {
      let j = i + 1;
      while (j < n) {
        const d = line.charCodeAt(j);
        if (d === 92) {
          j += 2;
          continue;
        }
        if (d === code) {
          j++;
          break;
        }
        j++;
      }
      tokens.push({ k: 4, v: line.slice(i, j) });
      i = j;
    } else {
      tokens.push({ k: 5, v: line[i] });
      i++;
    }
  }
  return tokens;
}

function tokenizeGenericLine(line) {
  const tokens = [];
  let i = 0;
  const n = line.length;
  while (i < n) {
    const code = line.charCodeAt(i);
    if (isWhitespaceCode(code)) {
      let j = i + 1;
      while (j < n && isWhitespaceCode(line.charCodeAt(j))) j++;
      tokens.push({ k: 0, v: line.slice(i, j) });
      i = j;
    } else if (code === 34 || code === 39) {
      let j = i + 1;
      while (j < n) {
        const d = line.charCodeAt(j);
        if (d === 92) {
          j += 2;
          continue;
        }
        if (d === code) {
          j++;
          break;
        }
        j++;
      }
      tokens.push({ k: 4, v: line.slice(i, j) });
      i = j;
    } else if (isIdentStart(code)) {
      let j = i + 1;
      while (j < n && isIdentChar(line.charCodeAt(j))) j++;
      tokens.push({ k: 2, v: line.slice(i, j) });
      i = j;
    } else if (isDigit(code)) {
      let j = i + 1;
      while (j < n && (isDigit(line.charCodeAt(j)) || line.charCodeAt(j) === 46)) j++;
      tokens.push({ k: 3, v: line.slice(i, j) });
      i = j;
    } else {
      tokens.push({ k: 5, v: line[i] });
      i++;
    }
  }
  return tokens;
}

function tokenizedCodeText(block) {
  const rendered = new Array(block.lines.length);
  for (let i = 0; i < block.lines.length; i++) {
    const tokens = block.lines[i];
    let line = '';
    for (let j = 0; j < tokens.length; j++) line += tokens[j].v;
    rendered[i] = line;
  }
  return rendered.join('\n') + (block.trailingNewline ? '\n' : '');
}

function responseFromTokenBlocks(blocks) {
  let out = '';
  for (const block of blocks) {
    if (block.type === 'code') {
      out += '```' + (block.lang || '') + '\n';
      out += tokenizedCodeText(block);
      out += '```\n';
    } else {
      out += block.text;
    }
  }
  return out;
}

function createTokenArraysCase() {
  const messages = [];
  let tokenLines = 0;
  let tokenCount = 0;
  return {
    name: 'token_arrays',
    update(turn, prompt, response, ref) {
      let blocks;
      let turnTokens = 0;
      if (turn === 0) {
        blocks = [{ type: 'text', text: response, lineCount: countLines(response) }];
      } else {
        const closing = response.lastIndexOf('```\n');
        if (closing < 6) throw new Error(`turn ${turn}: malformed token source`);
        const codeText = response.slice(6, closing);
        const remainder = response.slice(closing + 4);
        const trailingNewline = codeText.endsWith('\n');
        const bodyText = trailingNewline ? codeText.slice(0, -1) : codeText;
        const sourceLines = bodyText.split('\n');
        const lines = new Array(sourceLines.length);
        for (let i = 0; i < sourceLines.length; i++) {
          const tokens = tokenizeCodeLine(sourceLines[i]);
          lines[i] = tokens;
          turnTokens += tokens.length;
        }
        blocks = [
          {
            type: 'code',
            lang: 'ts',
            lines,
            lineCount: lines.length,
            trailingNewline,
          },
          { type: 'text', text: remainder, lineCount: countLines(remainder) },
        ];
        assertEqual(
          turnTokens,
          ref.codeLines * TOKENS_PER_GENERATED_CODE_LINE,
          `turn ${turn} token count`,
        );
      }
      messages.push(
        { role: 'user', turn, prompt },
        { role: 'assistant', turn, content: blocks },
      );
      const rebuilt = responseFromTokenBlocks(blocks);
      assertEqual(sha256String(rebuilt), ref.responseDigest, `turn ${turn} token digest`);
      assertEqual(utf8Bytes(rebuilt), ref.responseBytes, `turn ${turn} token bytes`);
      const counts = scanResponseCounts(rebuilt);
      assertEqual(counts.lines, ref.responseLines, `turn ${turn} token line count`);
      assertEqual(counts.codeBlocks, ref.codeBlocks, `turn ${turn} token code blocks`);
      assertEqual(counts.codeLines, ref.codeLines, `turn ${turn} token code lines`);
      assertEqual(blocksLineCount(blocks), ref.responseLines, `turn ${turn} token block lines`);
      for (const block of blocks) {
        if (block.type === 'code') {
          tokenLines += block.lines.length;
          tokenCount += turnTokens;
        }
      }
      return null;
    },
    retained() {
      return { messages: messages.length, token_lines: tokenLines, tokens: tokenCount };
    },
    finalize(streamDigest, streamBytes) {
      const hash = createHash('sha256');
      let bytes = 0;
      for (let i = 0; i < messages.length; i += 2) {
        const user = messages[i];
        const assistant = messages[i + 1];
        const prompt = user.prompt;
        const response = responseFromTokenBlocks(assistant.content);
        hash.update(prompt, 'utf8');
        hash.update('\n');
        hash.update(response, 'utf8');
        hash.update('\n');
        bytes += utf8Bytes(prompt) + 1 + utf8Bytes(response) + 1;
      }
      const digest = hash.digest('hex');
      assertEqual(digest, streamDigest, 'token retained transcript digest');
      assertEqual(bytes, streamBytes, 'token retained transcript bytes');
      return {
        transcript_digest: digest,
        transcript_bytes: bytes,
        reconstruction_mode: 'retained',
      };
    },
  };
}

function createLayoutRowsCase(width, viewportHeight) {
  const rows = [];
  let logicalLines = 0;
  return {
    name: 'layout_rows',
    update(turn, prompt, response, ref) {
      const turnRows = layoutTurn(prompt, response, width, turn);
      const logicalCount = verifyTurnRows(turnRows, prompt, response, ref);
      for (const row of turnRows) rows.push(row);
      logicalLines += logicalCount;
      const visibleRows =
        rows.length <= viewportHeight ? rows.slice() : rows.slice(-viewportHeight);
      return { visibleRows };
    },
    retained() {
      return { rows: rows.length, logical_lines: logicalLines };
    },
    finalize(streamDigest, streamBytes) {
      const hash = createHash('sha256');
      let bytes = 0;
      let current = null;
      const flush = () => {
        if (current === null) return;
        hash.update(current, 'utf8');
        hash.update('\n');
        bytes += utf8Bytes(current) + 1;
        current = null;
      };
      for (const row of rows) {
        if (!row.wrap) {
          flush();
          current = row.text;
        } else {
          if (current === null) throw new Error('layout continuation without start');
          current += row.text;
        }
      }
      flush();
      const digest = hash.digest('hex');
      assertEqual(digest, streamDigest, 'layout retained transcript digest');
      assertEqual(bytes, streamBytes, 'layout retained transcript bytes');
      return {
        transcript_digest: digest,
        transcript_bytes: bytes,
        reconstruction_mode: 'retained',
      };
    },
  };
}

function createViewportOnlyCase(width, viewportHeight) {
  let ring = [];
  let rowsLayouted = 0;
  return {
    name: 'viewport_only',
    update(turn, prompt, response, ref) {
      const turnRows = layoutTurn(prompt, response, width, turn);
      verifyTurnRows(turnRows, prompt, response, ref);
      rowsLayouted += turnRows.length;
      if (turnRows.length >= viewportHeight) {
        ring = turnRows.slice(-viewportHeight);
      } else {
        const combined = ring.concat(turnRows);
        ring = combined.length > viewportHeight
          ? combined.slice(-viewportHeight)
          : combined;
      }
      return { visibleRows: ring };
    },
    retained() {
      return {
        ring_rows: ring.length,
        ring_capacity: viewportHeight,
        transcript_rows_layouted_total: rowsLayouted,
      };
    },
    finalize(streamDigest, streamBytes) {
      return {
        transcript_digest: streamDigest,
        transcript_bytes: streamBytes,
        reconstruction_mode: 'streaming',
      };
    },
  };
}

function createCase(caseName, width, viewportHeight) {
  if (caseName === 'raw_strings') return createRawStringsCase();
  if (caseName === 'parsed_messages') return createParsedMessagesCase();
  if (caseName === 'token_arrays') return createTokenArraysCase();
  if (caseName === 'layout_rows') return createLayoutRowsCase(width, viewportHeight);
  if (caseName === 'viewport_only') return createViewportOnlyCase(width, viewportHeight);
  throw new Error(`unknown case: ${caseName}`);
}

// ---------------------------------------------------------------------------
// Runtimes and memory sampling
// ---------------------------------------------------------------------------

function runtimeInfo() {
  const isBun = typeof Bun !== 'undefined';
  return {
    runtime: isBun ? 'bun' : 'node',
    node_process_version: process.version,
    bun_version: isBun ? Bun.version : null,
    exec_path: process.execPath,
    platform: process.platform,
    arch: process.arch,
    gc_exposed: typeof global.gc === 'function',
    pid: process.pid,
  };
}

function makeGc() {
  if (typeof global.gc === 'function') {
    return {
      method: 'global.gc',
      call() {
        global.gc();
        global.gc();
      },
    };
  }
  if (typeof Bun !== 'undefined' && Bun && typeof Bun.gc === 'function') {
    return {
      method: 'Bun.gc',
      call() {
        Bun.gc(true);
        Bun.gc(true);
      },
    };
  }
  throw new Error('live heap measurement requires --expose-gc');
}

function readSmapsRollup() {
  const text = readFileSync('/proc/self/smaps_rollup', 'utf8');
  const raw = {};
  for (const line of text.split('\n')) {
    const match = /^([A-Za-z0-9_()]+):\s+(\d+)\s+kB$/.exec(line.trim());
    if (match) raw[match[1]] = Number(match[2]);
  }
  if (!Number.isInteger(raw.Rss) || !Number.isInteger(raw.Pss)) {
    throw new Error('missing Rss/Pss in /proc/self/smaps_rollup');
  }
  return {
    raw_kib: raw,
    rss_kib: raw.Rss,
    pss_kib: raw.Pss,
    pss_anon_kib: raw.Pss_Anon ?? null,
    pss_file_kib: raw.Pss_File ?? null,
    private_dirty_kib: raw.Private_Dirty ?? null,
  };
}

function captureMemory() {
  const usage = process.memoryUsage();
  let liveHeap = usage.heapUsed;
  let bunHeapStats = null;
  if (bunJsc && typeof bunJsc.heapStats === 'function') {
    const stats = bunJsc.heapStats();
    liveHeap = stats.heapSize;
    bunHeapStats = {
      heap_size: stats.heapSize,
      heap_capacity: stats.heapCapacity,
      extra_memory_size: stats.extraMemorySize ?? null,
      object_count: stats.objectCount ?? null,
    };
  }
  const smaps = readSmapsRollup();
  return {
    heap_used_bytes: usage.heapUsed,
    heap_live_bytes: liveHeap,
    heap_total_bytes: usage.heapTotal,
    rss_bytes: usage.rss,
    external_bytes: usage.external ?? null,
    array_buffers_bytes: usage.arrayBuffers ?? null,
    bun_jsc_heap_stats: bunHeapStats,
    process_memory_usage_raw: {
      rss: usage.rss,
      heapTotal: usage.heapTotal,
      heapUsed: usage.heapUsed,
      external: usage.external ?? null,
      arrayBuffers: usage.arrayBuffers ?? null,
    },
    smaps_rollup: smaps,
  };
}

function captureAfterGc(gc) {
  gc.call();
  return captureMemory();
}

// ---------------------------------------------------------------------------
// Retention experiment
// ---------------------------------------------------------------------------

function runRetentionCase(caseName, params) {
  const { turns, lines, width, viewportHeight, checkpointEvery } = params;
  const gc = makeGc();
  const runtime = runtimeInfo();
  const checkpointTurns = new Set();
  for (let t = 0; t <= turns; t++) {
    if (t % checkpointEvery === 0 || t === turns) checkpointTurns.add(t);
  }
  const state = createCase(caseName, width, viewportHeight);
  const samples = [];
  const chain = createHash('sha256');
  chain.update('turn-check-chain-v1\n');
  const transcriptStream = createHash('sha256');
  let transcriptBytes = 0;
  let totalResponseBytes = 0;
  let totalResponseLines = 0;
  let totalCodeBlocks = 0;
  let totalCodeLines = 0;
  let turnChecks = 0;
  let lastViewportDigest = null;
  let lastVisibleRows = null;
  const started = performance.now();

  for (let turn = 0; turn <= turns; turn++) {
    const prompt = makePrompt(turn);
    const response = makeResponse(turn, lines);
    const promptDigest = sha256String(prompt);
    const responseDigest = sha256String(response);
    const responseBytes = utf8Bytes(response);
    const counts = scanResponseCounts(response);
    const expectedCodeBlocks = turn === 0 ? 0 : 1;
    const expectedCodeLines = turn === 0 ? 0 : lines;
    assertEqual(counts.codeBlocks, expectedCodeBlocks, `turn ${turn} generator code blocks`);
    assertEqual(counts.codeLines, expectedCodeLines, `turn ${turn} generator code lines`);
    assertEqual(counts.lines, countLines(response), `turn ${turn} generator line count`);

    const chunkHash = createHash('sha256');
    chunkHash.update(prompt, 'utf8');
    chunkHash.update('\n');
    chunkHash.update(response, 'utf8');
    chunkHash.update('\n');
    const ref = {
      turn,
      responseDigest,
      responseBytes,
      responseLines: counts.lines,
      codeBlocks: counts.codeBlocks,
      codeLines: counts.codeLines,
      turnChunkDigest: chunkHash.digest('hex'),
      turnChunkBytes: utf8Bytes(prompt) + 1 + responseBytes + 1,
      width,
      viewportHeight,
    };

    const updateResult = state.update(turn, prompt, response, ref);
    const visibleRows = updateResult
      ? updateResult.visibleRows
      : tailViewportRows(prompt, response, width, viewportHeight, turn);
    const viewportDigest = rowsDigest(visibleRows);
    lastViewportDigest = viewportDigest;
    lastVisibleRows = visibleRows;

    transcriptStream.update(prompt, 'utf8');
    transcriptStream.update('\n');
    transcriptStream.update(response, 'utf8');
    transcriptStream.update('\n');
    transcriptBytes += ref.turnChunkBytes;
    totalResponseBytes += responseBytes;
    totalResponseLines += counts.lines;
    totalCodeBlocks += counts.codeBlocks;
    totalCodeLines += counts.codeLines;

    chain.update(
      `turn-check-v1|${turn}|${promptDigest}|${responseDigest}|${responseBytes}|` +
        `${counts.lines}|${counts.codeBlocks}|${viewportDigest}\n`,
    );
    turnChecks++;

    if (checkpointTurns.has(turn)) {
      const memory = captureAfterGc(gc);
      samples.push({
        turn,
        response_digest: responseDigest,
        response_bytes: responseBytes,
        response_lines: counts.lines,
        code_blocks: counts.codeBlocks,
        code_lines: counts.codeLines,
        viewport_rows: visibleRows.length,
        viewport_digest: viewportDigest,
        retained: state.retained(),
        memory,
      });
    }
  }

  const streamDigest = transcriptStream.digest('hex');
  const final = state.finalize(streamDigest, transcriptBytes);
  assertEqual(final.transcript_digest, streamDigest, 'case final transcript digest parity');
  assertEqual(final.transcript_bytes, transcriptBytes, 'case final transcript byte parity');
  const elapsedMs = Math.round((performance.now() - started) * 1000) / 1000;

  return {
    mode: 'retention',
    schema: SCHEMA,
    runtime,
    gc_method: gc.method,
    params: { case: caseName, turns, lines, width, viewportHeight, checkpointEvery },
    checkpoint_turns: [...checkpointTurns].sort((a, b) => a - b),
    elapsed_ms: elapsedMs,
    turns_processed: turns + 1,
    turns_verified: turnChecks,
    transcript_digest: streamDigest,
    transcript_bytes: transcriptBytes,
    reconstructed_transcript_digest: final.reconstruction_mode === 'retained'
      ? final.transcript_digest
      : null,
    reconstructed_transcript_bytes: final.reconstruction_mode === 'retained'
      ? final.transcript_bytes
      : null,
    reconstruction_mode: final.reconstruction_mode,
    retained_reconstruction_available: final.reconstruction_mode === 'retained',
    turn_chain_digest: chain.digest('hex'),
    final_viewport_digest: lastViewportDigest,
    final_viewport_rows: lastVisibleRows ? lastVisibleRows.length : 0,
    totals: {
      response_bytes: totalResponseBytes,
      response_lines: totalResponseLines,
      code_blocks: totalCodeBlocks,
      code_lines: totalCodeLines,
    },
    checks: {
      all_turn_checks_passed: turnChecks === turns + 1,
      case_counts_verified_each_turn: true,
      reconstruction_matches_stream:
        final.transcript_digest === streamDigest &&
        final.transcript_bytes === transcriptBytes,
    },
    samples,
  };
}

// ---------------------------------------------------------------------------
// Smaller allocation-amplification sub-experiment by body type
// ---------------------------------------------------------------------------

function makeBodyPayload(body, targetBytes) {
  if (body === 'plain_text') {
    const lines = [];
    let bytes = 0;
    let i = 0;
    while (bytes < targetBytes) {
      const extra = i % 101 === 0 ? ' — café' : '';
      const line =
        `Paragraph ${String(i).padStart(6, '0')}: the quick brown fox jumps over ` +
        `the lazy dog; deterministic prose body ${i % 23} x${'x'.repeat(i % 7)}${extra}\n`;
      lines.push(line);
      bytes += utf8Bytes(line);
      i++;
    }
    return lines.join('');
  }
  if (body === 'code_block') {
    const lines = [];
    let bytes = 0;
    let i = 0;
    while (bytes < targetBytes) {
      const line = `const record_${i} = {name:"sample", count:${(i % 999) * 13}};\n`;
      lines.push(line);
      bytes += utf8Bytes(line);
      i++;
    }
    return lines.join('');
  }
  if (body === 'tool_result_json') {
    const items = [];
    let bytes = 0;
    let i = 0;
    while (bytes < targetBytes) {
      const item = {
        id: i,
        path: `src/module_${i % 97}/file_${i}.ts`,
        status: i % 3 === 0 ? 'ok' : 'skip',
        line: i * 7,
        note:
          `generated tool result record ${i} "quoted" \\ slash` +
          (i % 211 === 0 ? ' — café' : ''),
      };
      items.push(item);
      bytes += JSON.stringify(item).length + 1;
      i++;
    }
    return JSON.stringify({
      tool: 'read',
      version: 1,
      items,
      summary: { count: items.length },
    });
  }
  throw new Error(`unknown body: ${body}`);
}

function splitLinesPreserve(text) {
  const trailing = text.endsWith('\n');
  const body = trailing ? text.slice(0, -1) : text;
  return { lines: body.split('\n'), trailing };
}

function buildAllocRep(body, repName, payload) {
  if (repName === 'raw_string') return { rep: payload };
  if (repName === 'message_objects') {
    if (body === 'tool_result_json') {
      const parsed = JSON.parse(payload);
      return {
        rep: {
          role: 'tool',
          content: [{ type: 'tool_result', tool_use_id: 'call_1', body: parsed }],
        },
      };
    }
    if (body === 'code_block') {
      const lineCount = splitLinesPreserve(payload).lines.length;
      return {
        rep: {
          role: 'assistant',
          content: [{ type: 'code', lang: 'ts', lineCount, text: payload }],
        },
      };
    }
    return {
      rep: { role: 'assistant', content: [{ type: 'text', text: payload }] },
    };
  }
  if (repName === 'token_arrays') {
    const split = splitLinesPreserve(payload);
    const lines = new Array(split.lines.length);
    for (let i = 0; i < split.lines.length; i++) {
      lines[i] = body === 'code_block'
        ? tokenizeCodeLine(split.lines[i])
        : tokenizeGenericLine(split.lines[i]);
    }
    return {
      rep: { type: 'tokens', body_kind: body, lines, trailing_newline: split.trailing },
    };
  }
  if (repName === 'layout_rows') {
    const split = splitLinesPreserve(payload);
    const rows = [];
    for (let li = 0; li < split.lines.length; li++) {
      const segments = wrapSegments(split.lines[li], 120);
      for (let s = 0; s < segments.length; s++) {
        rows.push({ text: segments[s], kind: 'body', wrap: s > 0 });
      }
    }
    return {
      rep: { type: 'layout_rows', rows, trailing_newline: split.trailing },
    };
  }
  throw new Error(`unknown allocation representation: ${repName}`);
}

function reconstructAllocRep(body, repName, rep) {
  if (repName === 'raw_string') return rep;
  if (repName === 'message_objects') {
    if (body === 'tool_result_json') {
      return JSON.stringify(rep.content[0].body);
    }
    return rep.content[0].text;
  }
  if (repName === 'token_arrays') {
    const rendered = new Array(rep.lines.length);
    for (let i = 0; i < rep.lines.length; i++) {
      const tokens = rep.lines[i];
      let line = '';
      for (let j = 0; j < tokens.length; j++) line += tokens[j].v;
      rendered[i] = line;
    }
    return rendered.join('\n') + (rep.trailing_newline ? '\n' : '');
  }
  if (repName === 'layout_rows') {
    let out = '';
    let firstLogical = true;
    for (const row of rep.rows) {
      if (!row.wrap) {
        if (!firstLogical) out += '\n';
        firstLogical = false;
        out += row.text;
      } else {
        out += row.text;
      }
    }
    if (rep.trailing_newline) out += '\n';
    return out;
  }
  throw new Error(`unknown allocation representation: ${repName}`);
}

function runAllocCell(body, repName, targetBytes) {
  if (!BODIES.includes(body)) throw new Error(`unknown body: ${body}`);
  if (!ALLOC_REPS.includes(repName)) throw new Error(`unknown rep: ${repName}`);
  const gc = makeGc();
  const runtime = runtimeInfo();

  // Warm the code paths on a small payload, then collect before the baseline.
  {
    let warm = makeBodyPayload(body, 4096);
    let warmBuilt = buildAllocRep(body, repName, warm);
    warm = null;
    warmBuilt = null;
  }
  gc.call();
  const baseline = captureMemory();
  let payload = makeBodyPayload(body, targetBytes);
  const payloadBytes = utf8Bytes(payload);
  const payloadDigest = sha256String(payload);
  const built = buildAllocRep(body, repName, payload);
  payload = null;
  const peakPreGc = captureMemory();
  gc.call();
  const retainedAfterGc = captureMemory();
  const reconstructed = reconstructAllocRep(body, repName, built.rep);
  const reconstructedDigest = sha256String(reconstructed);
  assertEqual(reconstructedDigest, payloadDigest, `${body}/${repName} allocation roundtrip digest`);
  assertEqual(utf8Bytes(reconstructed), payloadBytes, `${body}/${repName} allocation roundtrip bytes`);

  const heapPeakDelta = peakPreGc.heap_live_bytes - baseline.heap_live_bytes;
  const heapRetainedDelta = retainedAfterGc.heap_live_bytes - baseline.heap_live_bytes;
  const rssPeakDelta = peakPreGc.rss_bytes - baseline.rss_bytes;
  const pssRetainedDeltaKib = retainedAfterGc.smaps_rollup.pss_kib - baseline.smaps_rollup.pss_kib;
  return {
    mode: 'alloc',
    schema: SCHEMA,
    runtime,
    gc_method: gc.method,
    body,
    rep: repName,
    target_bytes: targetBytes,
    payload_bytes: payloadBytes,
    payload_digest: payloadDigest,
    verified: true,
    reconstructed_payload_digest: reconstructedDigest,
    verification_note: 'digest verification runs after retained heap sampling',
    heap_metric: bunJsc ? 'bun:jsc heapStats().heapSize' : 'process.memoryUsage().heapUsed',
    baseline_after_gc: baseline,
    peak_pre_gc: peakPreGc,
    retained_after_gc: retainedAfterGc,
    live_heap_peak_delta_bytes: heapPeakDelta,
    live_heap_retained_delta_bytes: heapRetainedDelta,
    pre_gc_growth_amplification: heapPeakDelta / payloadBytes,
    peak_rss_growth_amplification: rssPeakDelta / payloadBytes,
    retained_amplification: heapRetainedDelta / payloadBytes,
    rss_peak_delta_bytes: rssPeakDelta,
    pss_retained_delta_kib: pssRetainedDeltaKib,
  };
}

// ---------------------------------------------------------------------------
// Self-test
// ---------------------------------------------------------------------------

function runSelfTest() {
  const checks = [];
  const check = (name, condition, detail) => {
    if (!condition) throw new Error(`self-test failed: ${name}: ${String(detail)}`);
    checks.push({ name, ok: true });
  };
  const custom = '```ts\nconst café = "é😀";\nconst y = 1; // ç\n```\nENDREPLY0001';
  const customCounts = scanResponseCounts(custom);
  check('custom_counts', customCounts.lines === 5 && customCounts.codeBlocks === 1 && customCounts.codeLines === 2, customCounts);
  const customDigest = sha256String(custom);

  const blocks = parseResponseBlocks(custom, 1).blocks;
  check('parsed_roundtrip', sha256String(responseFromBlocks(blocks)) === customDigest, 'digest');

  const tokenLines = custom.slice(6, custom.lastIndexOf('```\n')).slice(0, -1).split('\n')
    .map((line) => tokenizeCodeLine(line));
  const tokenBlocks = [
    { type: 'code', lang: 'ts', lines: tokenLines, lineCount: tokenLines.length, trailingNewline: true },
    { type: 'text', text: 'ENDREPLY0001', lineCount: 1 },
  ];
  check('token_roundtrip', sha256String(responseFromTokenBlocks(tokenBlocks)) === customDigest, 'digest');

  const customRows = layoutTurn('CTXMARK_0001 generate a sample', custom, 7, 1);
  const customChunk = 'CTXMARK_0001 generate a sample\n' + custom + '\n';
  const logical = logicalLinesFromRows(customRows);
  check('layout_roundtrip', logical.join('\n') + '\n' === customChunk, logical.length);
  check('layout_wrap_segments', customRows.some((row) => row.wrap), 'expected wrapping');

  for (const turn of [0, 1]) {
    const prompt = makePrompt(turn);
    const response = makeResponse(turn, 20);
    const fullRows = layoutTurn(prompt, response, 10, turn);
    const expected = fullRows.slice(-5).map((r) => ({ text: r.text, kind: r.kind, wrap: r.wrap }));
    const tail = tailViewportRows(prompt, response, 10, 5, turn);
    check(
      `tail_viewport_turn_${turn}`,
      rowsDigest(expected) === rowsDigest(tail),
      { expected: expected.length, tail: tail.length },
    );
  }

  // Mini end-to-end retention run across all cases.
  const miniParams = { turns: 2, lines: 4, width: 20, viewportHeight: 3, checkpointEvery: 1 };
  const mini = {};
  for (const caseName of CASES) {
    mini[caseName] = runRetentionCase(caseName, miniParams);
  }
  const ref = mini.raw_strings;
  for (const caseName of CASES) {
    const item = mini[caseName];
    check(`mini_${caseName}_turns`, item.turns_verified === 3, item.turns_verified);
    check(`mini_${caseName}_transcript`, item.transcript_digest === ref.transcript_digest, item.transcript_digest);
    check(`mini_${caseName}_bytes`, item.transcript_bytes === ref.transcript_bytes, item.transcript_bytes);
    check(`mini_${caseName}_chain`, item.turn_chain_digest === ref.turn_chain_digest, item.turn_chain_digest);
    check(`mini_${caseName}_viewport`, item.final_viewport_digest === ref.final_viewport_digest, item.final_viewport_digest);
  }

  // Allocation representation roundtrips for all body/rep cells on small inputs.
  for (const body of BODIES) {
    let payload = makeBodyPayload(body, 4096);
    const digest = sha256String(payload);
    for (const repName of ALLOC_REPS) {
      const built = buildAllocRep(body, repName, payload);
      const rebuilt = reconstructAllocRep(body, repName, built.rep);
      check(`alloc_${body}_${repName}`, sha256String(rebuilt) === digest, 'digest');
    }
    payload = null;
  }

  return {
    mode: 'self-test',
    schema: SCHEMA,
    ok: true,
    checks: checks.length,
    check_names: checks.map((item) => item.name),
    runtime: runtimeInfo(),
  };
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

function main() {
  const args = parseArgs(process.argv.slice(2));
  const mode = typeof args.mode === 'string' ? args.mode : 'retention';
  let result;
  if (mode === 'self-test') {
    result = runSelfTest();
  } else if (mode === 'retention') {
    const caseName = args.case;
    if (!CASES.includes(caseName)) throw new Error(`--case must be one of ${CASES.join(', ')}`);
    result = runRetentionCase(caseName, {
      turns: intArg(args.turns, 650, 'turns'),
      lines: intArg(args.lines, 1000, 'lines'),
      width: intArg(args.width, 120, 'width'),
      viewportHeight: intArg(args.viewport, 40, 'viewport'),
      checkpointEvery: intArg(args['checkpoint-every'], 100, 'checkpoint-every'),
    });
  } else if (mode === 'alloc') {
    const body = args.body;
    const repName = args.rep;
    const targetBytes = intArg(args['target-bytes'], 1048576, 'target-bytes');
    result = runAllocCell(body, repName, targetBytes);
  } else {
    throw new Error(`unknown mode: ${mode}`);
  }
  process.stdout.write(JSON.stringify(result) + '\n');
}

try {
  main();
} catch (error) {
  process.stderr.write((error && error.stack) ? error.stack + '\n' : String(error) + '\n');
  process.exitCode = 1;
}
