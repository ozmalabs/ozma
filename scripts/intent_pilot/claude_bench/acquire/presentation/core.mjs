// Shared deterministic text pipeline: width, wrapping, tokenization, rendering.
// Both hosts call these pure functions so visible viewport bytes and metrics
// can only differ if their storage/indexing logic is wrong.

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

export const DEFAULT_COLS = 120;
export const DEFAULT_ROWS = 40;
export const DEFAULT_TAB_WIDTH = 8;

const KEYWORDS = new Set([
  "const", "let", "var", "function", "return", "if", "else", "import",
  "export", "from", "type", "interface", "class", "extends", "new", "true",
  "false", "null", "undefined", "async", "await", "for", "while", "of",
  "in", "switch", "case", "break", "continue", "throw", "try", "catch",
]);

const STYLES = {
  keyword: "\x1b[36m",
  string: "\x1b[32m",
  number: "\x1b[35m",
  ident: "\x1b[34m",
  punct: "\x1b[90m",
  comment: "\x1b[33m",
  user: "\x1b[1m",
  fence: "\x1b[33m",
};

const TOKEN_RE = new RegExp(
  [
    "\\s+",
    '"[^"\\n]*"',
    "'[^'\\n]*'",
    "`[^`]*`",
    "\\/\\/.*$",
    "\\b\\d+(?:\\.\\d+)?\\b",
    "[A-Za-z_$][\\w$]*",
    "[{}()\\[\\];,.:=+\\-*/<>!&|?]+",
    "[\\s\\S]",
  ].join("|"),
  "gu",
);

const PLAIN_TOKEN = Object.freeze([{ kind: "plain", start: 0, end: 0 }]);

function isZeroWidthCodePoint(cp) {
  if (cp < 0x20 || (cp >= 0x7f && cp < 0xa0)) return true;
  return (
    cp === 0x00ad ||
    (cp >= 0x0300 && cp <= 0x036f) ||
    (cp >= 0x0483 && cp <= 0x0489) ||
    (cp >= 0x0591 && cp <= 0x05bd) ||
    (cp >= 0x0610 && cp <= 0x061a) ||
    (cp >= 0x064b && cp <= 0x065f) ||
    (cp >= 0x1ab0 && cp <= 0x1aff) ||
    (cp >= 0x1dc0 && cp <= 0x1dff) ||
    (cp >= 0x200b && cp <= 0x200f) ||
    (cp >= 0x202a && cp <= 0x202e) ||
    (cp >= 0x2060 && cp <= 0x2064) ||
    (cp >= 0x2066 && cp <= 0x206f) ||
    (cp >= 0x20d0 && cp <= 0x20ff) ||
    (cp >= 0xfe00 && cp <= 0xfe0f) ||
    (cp >= 0xfe20 && cp <= 0xfe2f) ||
    cp === 0xfeff ||
    (cp >= 0xe0100 && cp <= 0xe01ef) ||
    (cp >= 0xe0000 && cp <= 0xe007f)
  );
}

function isWideCodePoint(cp) {
  return (
    (cp >= 0x1100 && cp <= 0x115f) ||
    (cp >= 0x2329 && cp <= 0x232a) ||
    (cp >= 0x2e80 && cp <= 0x303e) ||
    (cp >= 0x3041 && cp <= 0x33ff) ||
    (cp >= 0x3400 && cp <= 0x4dbf) ||
    (cp >= 0x4e00 && cp <= 0x9fff) ||
    (cp >= 0xa000 && cp <= 0xa4cf) ||
    (cp >= 0xa960 && cp <= 0xa97f) ||
    (cp >= 0xac00 && cp <= 0xd7a3) ||
    (cp >= 0xf900 && cp <= 0xfaff) ||
    (cp >= 0xfe10 && cp <= 0xfe19) ||
    (cp >= 0xfe30 && cp <= 0xfe6f) ||
    (cp >= 0xff00 && cp <= 0xff60) ||
    (cp >= 0xffe0 && cp <= 0xffe6) ||
    (cp >= 0x1f300 && cp <= 0x1faff) ||
    (cp >= 0x20000 && cp <= 0x2fffd) ||
    (cp >= 0x30000 && cp <= 0x3fffd)
  );
}

export function charWidth(cp, column = 0, tabWidth = DEFAULT_TAB_WIDTH) {
  if (cp === 0x09) {
    const mod = ((column % tabWidth) + tabWidth) % tabWidth;
    return tabWidth - mod;
  }
  if (isZeroWidthCodePoint(cp)) return 0;
  if (isWideCodePoint(cp)) return 2;
  return 1;
}

export function validatePositiveInt(name, value) {
  if (!Number.isSafeInteger(value) || value <= 0) {
    throw new RangeError(`${name} must be a positive safe integer`);
  }
  return value;
}

export function validateHostDimensions(rows, cols, tabWidth) {
  validatePositiveInt("rows", rows);
  validatePositiveInt("cols", cols);
  validatePositiveInt("tabWidth", tabWidth);
}

// Expand a raw UTF-16 slice starting at display column 0. Tabs become spaces.
export function expandSlice(raw, start, end, tabWidth = DEFAULT_TAB_WIDTH) {
  let text = "";
  let width = 0;
  let offset = start;
  while (offset < end) {
    const cp = raw.codePointAt(offset);
    const len = cp > 0xffff && offset + 1 < end ? 2 : 1;
    if (cp === 0x09) {
      const w = charWidth(cp, width, tabWidth);
      text += " ".repeat(w);
      width += w;
    } else {
      text += raw.slice(offset, offset + len);
      width += charWidth(cp, width, tabWidth);
    }
    offset += len;
  }
  return { text, width };
}

// Column geometry only: UTF-16 ranges and display widths of wrapped rows.
export function wrapSegments(raw, cols, tabWidth = DEFAULT_TAB_WIDTH) {
  validatePositiveInt("cols", cols);
  const segments = [];
  let rowStart = 0;
  let rowWidth = 0;
  let rowHasChars = false;
  let offset = 0;
  while (offset < raw.length) {
    const cp = raw.codePointAt(offset);
    const len = cp > 0xffff ? 2 : 1;
    let w = charWidth(cp, rowWidth, tabWidth);
    if (rowHasChars && rowWidth + w > cols) {
      segments.push({ start: rowStart, end: offset, width: rowWidth });
      rowStart = offset;
      rowWidth = 0;
      rowHasChars = false;
      w = charWidth(cp, 0, tabWidth);
    }
    rowWidth += w;
    rowHasChars = true;
    offset += len;
  }
  segments.push({ start: rowStart, end: raw.length, width: rowWidth });
  return segments;
}

export function layoutLine(raw, cols, tabWidth = DEFAULT_TAB_WIDTH) {
  const segments = wrapSegments(raw, cols, tabWidth);
  const rows = segments.map((segment) => {
    const expanded = expandSlice(raw, segment.start, segment.end, tabWidth);
    return {
      start: segment.start,
      end: segment.end,
      width: expanded.width,
      plain: expanded.text,
    };
  });
  let width = 0;
  for (const row of rows) width += row.width;
  return { width, rows };
}

export function tokenizeLine(raw) {
  const tokens = [];
  TOKEN_RE.lastIndex = 0;
  let match;
  while ((match = TOKEN_RE.exec(raw)) !== null) {
    const text = match[0];
    const start = match.index;
    const end = start + text.length;
    let kind = "plain";
    const first = text[0];
    const code = text.charCodeAt(0);
    if (code === 32 || code === 9 || code === 10 || code === 13) kind = "space";
    else if (first === '"' || first === "'" || first === "`") kind = "string";
    else if (first === "/" && text[1] === "/") kind = "comment";
    else if (first >= "0" && first <= "9") kind = "number";
    else if (
      (first >= "A" && first <= "Z") ||
      (first >= "a" && first <= "z") ||
      first === "_" ||
      first === "$"
    ) {
      kind = KEYWORDS.has(text) ? "keyword" : "ident";
    } else if ("{}()[];,.:=+-*/<>!&|?".includes(first)) kind = "punct";
    tokens.push({ kind, start, end });
    if (text.length === 0) break;
  }
  return tokens;
}

export function plainTokens(kind, length) {
  if (length === 0) return PLAIN_TOKEN;
  return [{ kind, start: 0, end: length }];
}

export function renderRow(raw, tokens, segment, tabWidth = DEFAULT_TAB_WIDTH, ansi = true) {
  const start = segment.start;
  const end = segment.end;
  let output = "";
  let column = 0;
  let covered = start;
  for (const token of tokens) {
    if (token.end <= start) continue;
    if (token.start >= end) break;
    const tokenStart = Math.max(token.start, start);
    const tokenEnd = Math.min(token.end, end);
    if (tokenStart > covered) {
      const gap = expandSliceAtColumn(raw, covered, tokenStart, tabWidth, column);
      output += gap.text;
      column += gap.width;
    }
    const expanded = expandSlice(raw, tokenStart, tokenEnd, tabWidth);
    // expandSlice starts at column 0, so re-expand tabs relative to running column
    // when the slice contains a tab.
    let chunk = expanded.text;
    let chunkWidth = expanded.width;
    if (raw.slice(tokenStart, tokenEnd).includes("\t")) {
      const rel = expandSliceAtColumn(raw, tokenStart, tokenEnd, tabWidth, column);
      chunk = rel.text;
      chunkWidth = rel.width;
    }
    const style = ansi ? STYLES[token.kind] : undefined;
    if (style && chunk.length > 0) output += `${style}${chunk}\x1b[0m`;
    else output += chunk;
    column += chunkWidth;
    covered = tokenEnd;
  }
  if (covered < end) {
    const tail = expandSliceAtColumn(raw, covered, end, tabWidth, column);
    output += tail.text;
    column += tail.width;
  }
  return { text: output, plain: expandSliceAtColumn(raw, start, end, tabWidth, 0).text, width: column };
}

function expandSliceAtColumn(raw, start, end, tabWidth, columnStart) {
  let text = "";
  let column = columnStart;
  let offset = start;
  while (offset < end) {
    const cp = raw.codePointAt(offset);
    const len = cp > 0xffff && offset + 1 < end ? 2 : 1;
    if (cp === 0x09) {
      const w = charWidth(cp, column, tabWidth);
      text += " ".repeat(w);
      column += w;
    } else {
      text += raw.slice(offset, offset + len);
      column += charWidth(cp, column, tabWidth);
    }
    offset += len;
  }
  return { text, width: column - columnStart };
}

export function styleKindForLine(kind) {
  if (kind === "code") return "code";
  return kind;
}

export function tokensForLine(raw, kind) {
  if (kind === "code") return tokenizeLine(raw);
  return plainTokens(kind, raw.length);
}

// Count assistant logical lines without materializing them.
export function countLines(text) {
  let count = 1;
  let offset = 0;
  while (offset < text.length) {
    const next = text.indexOf("\n", offset);
    if (next < 0) break;
    count += 1;
    offset = next + 1;
  }
  return count;
}

// Return a bounded window of lines from text without splitting the whole value.
export function sliceLines(text, startLine, count) {
  let line = 0;
  let offset = 0;
  while (line < startLine) {
    const next = text.indexOf("\n", offset);
    if (next < 0) return [];
    offset = next + 1;
    line += 1;
  }
  const result = [];
  for (let i = 0; i < count; i += 1) {
    const next = text.indexOf("\n", offset);
    if (next < 0) {
      result.push(text.slice(offset));
      break;
    }
    result.push(text.slice(offset, next));
    offset = next + 1;
  }
  return result;
}

// Fence state scan is limited to locating the requested assistant window.
export function classifyAssistantWindow(assistant, startLine, lines) {
  let inCode = false;
  let offset = 0;
  let line = 0;
  while (line < startLine) {
    const next = assistant.indexOf("\n", offset);
    if (next < 0) return [];
    const value = assistant.slice(offset, next);
    if (value.startsWith("```")) inCode = !inCode;
    offset = next + 1;
    line += 1;
  }
  const result = [];
  for (const raw of lines) {
    if (raw.startsWith("```")) {
      result.push({ raw, kind: "fence" });
      inCode = !inCode;
    } else {
      result.push({ raw, kind: inCode ? "code" : "text" });
    }
  }
  return result;
}

export function validateTurn(turn, expectedIndex) {
  if (turn === null || typeof turn !== "object") {
    throw new TypeError("turn must be an object");
  }
  if (turn.turn !== expectedIndex) {
    throw new RangeError(
      `turn index must be sequential (expected ${expectedIndex}, got ${turn.turn})`,
    );
  }
  if (typeof turn.user !== "string" || typeof turn.assistant !== "string") {
    throw new TypeError("turn.user and turn.assistant must be strings");
  }
  return turn;
}

export function normalizeScrollArgs(turnCount, turn, line, totalLines = null) {
  if (turnCount <= 0) throw new RangeError("cannot scroll an empty host");
  if (!Number.isSafeInteger(turn) || turn < 0 || turn >= turnCount) {
    throw new RangeError(`turn must be an integer in [0, ${turnCount - 1}]`);
  }
  if (!Number.isSafeInteger(line) || line < 0) {
    throw new RangeError("line must be a non-negative safe integer");
  }
  if (totalLines !== null && turn === turnCount && line >= totalLines) {
    throw new RangeError("line out of range");
  }
  return { turn, line };
}

export function normalizeGlobalLine(totalLines, line) {
  if (totalLines <= 0) throw new RangeError("cannot scroll an empty host");
  if (!Number.isSafeInteger(line) || line < 0) {
    throw new RangeError("global line must be a non-negative safe integer");
  }
  return Math.min(line, totalLines - 1);
}

export function makeViewportRow(turn, localLine, rowInLine, rowsInLine, kind, row, renderedText) {
  return {
    turn,
    line: localLine,
    rowInLine,
    rowsInLine,
    kind,
    width: row.width,
    cells: row.width,
    plain: row.plain,
    text: renderedText,
  };
}

export function buildViewport(requestedTurn, requestedLocal, startGlobalLine, totalLines, rows, cols, viewportRows) {
  const metrics = {
    startGlobalLine,
    totalLines,
    requestedTurn,
    requestedLine: requestedLocal,
    rows,
    cols,
    rowCount: viewportRows.length,
    widths: viewportRows.map((row) => row.width),
    cells: viewportRows.map((row) => row.cells),
    kinds: viewportRows.map((row) => row.kind),
    refs: viewportRows.map((row) => `${row.turn}:${row.line}:${row.rowInLine}/${row.rowsInLine}`),
  };
  const text = viewportRows.map((row) => row.text).join("\n");
  return {
    turn: requestedTurn,
    line: requestedLocal,
    startGlobalLine,
    totalLines,
    rows,
    cols,
    text,
    lines: viewportRows,
    metrics,
  };
}

export function canonicalViewport(viewport) {
  return {
    turn: viewport.turn,
    line: viewport.line,
    startGlobalLine: viewport.startGlobalLine,
    totalLines: viewport.totalLines,
    rows: viewport.rows,
    cols: viewport.cols,
    text: viewport.text,
    lines: viewport.lines,
    metrics: viewport.metrics,
  };
}

export function sha256Text(...parts) {
  const hash = createHash("sha256");
  for (const part of parts) hash.update(part);
  return hash.digest("hex");
}

export function digestViewport(viewport) {
  return sha256Text(JSON.stringify(canonicalViewport(viewport)));
}

export function digestViewports(viewports) {
  const hash = createHash("sha256");
  for (const viewport of viewports) {
    hash.update(JSON.stringify(canonicalViewport(viewport)));
    hash.update("\n");
  }
  return hash.digest("hex");
}

export function percentile(sorted, fraction) {
  if (sorted.length === 0) return 0;
  const index = Math.min(sorted.length - 1, Math.max(0, Math.ceil(sorted.length * fraction) - 1));
  return sorted[index];
}

export function timingStats(samplesMs) {
  if (samplesMs.length === 0) {
    return { count: 0, total_ms: 0, mean_ms: 0, median_ms: 0, p95_ms: 0, max_ms: 0 };
  }
  let total = 0;
  let max = 0;
  for (const value of samplesMs) {
    total += value;
    if (value > max) max = value;
  }
  const sorted = [...samplesMs].sort((a, b) => a - b);
  const round = (value) => Math.round(value * 1000) / 1000;
  return {
    count: samplesMs.length,
    total_ms: round(total),
    mean_ms: round(total / samplesMs.length),
    median_ms: round(percentile(sorted, 0.5)),
    p95_ms: round(percentile(sorted, 0.95)),
    max_ms: round(max),
  };
}

export function readSmapsRollup() {
  let text;
  try {
    text = readFileSync("/proc/self/smaps_rollup", "utf8");
  } catch (error) {
    throw new Error(`cannot read /proc/self/smaps_rollup: ${error.message}`);
  }
  const result = {};
  for (const line of text.split("\n")) {
    const match = /^([A-Za-z_]+):\s+(\d+)\s+kB$/.exec(line.trim());
    if (match) result[match[1]] = Number(match[2]);
  }
  return {
    rss_kib: result.Rss ?? null,
    pss_kib: result.Pss ?? null,
    pss_anon_kib: result.Pss_Anon ?? null,
    pss_file_kib: result.Pss_File ?? null,
  };
}
