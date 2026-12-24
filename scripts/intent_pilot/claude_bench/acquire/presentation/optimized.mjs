// Optimized host: raw transcript records live on disk behind a byte-offset
// index. Parse/highlight/layout work is bounded to the visible viewport plus a
// fixed read-ahead window, and all derived objects pass through byte-capped LRUs.

import {
  closeSync,
  fsyncSync,
  mkdtempSync,
  openSync,
  readSync,
  rmSync,
  writeSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  DEFAULT_COLS,
  DEFAULT_ROWS,
  DEFAULT_TAB_WIDTH,
  buildViewport,
  classifyAssistantWindow,
  countLines,
  expandSlice,
  layoutLine,
  makeViewportRow,
  normalizeGlobalLine,
  normalizeScrollArgs,
  plainTokens,
  renderRow,
  sliceLines,
  tokenizeLine,
  validateHostDimensions,
  validateTurn,
  wrapSegments,
} from "./core.mjs";
import { LRUCache } from "./lru.mjs";

const RECORD_MAGIC = 0x4f5a5450; // "OZTP"
const HEADER_BYTES = 12;
const DEFAULT_CACHE_BYTES = 128 * 1024;
export const READ_AHEAD_LINES = 16;
export const READ_AHEAD_TURNS = 2;

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let c = n;
    for (let k = 0; k < 8; k += 1) {
      c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[n] = c >>> 0;
  }
  return table;
})();

export function crc32(buffer) {
  let crc = 0xffffffff;
  for (let i = 0; i < buffer.length; i += 1) {
    crc = CRC_TABLE[(crc ^ buffer[i]) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

export class OptimizedHost {
  constructor(options = {}) {
    const rows = options.rows ?? DEFAULT_ROWS;
    const cols = options.cols ?? DEFAULT_COLS;
    const tabWidth = options.tabWidth ?? DEFAULT_TAB_WIDTH;
    validateHostDimensions(rows, cols, tabWidth);
    const perCache = options.cacheBytes ?? DEFAULT_CACHE_BYTES;
    if (!Number.isSafeInteger(perCache) || perCache <= 0) {
      throw new RangeError("cacheBytes must be a positive safe integer");
    }
    this.rows = rows;
    this.cols = cols;
    this.tabWidth = tabWidth;
    this.index = [];
    this.totalLines = 0;
    this.fileBytes = 0;
    this.readAheadLines = READ_AHEAD_LINES;
    this.readAheadTurns = READ_AHEAD_TURNS;

    this.tokens = new LRUCache("tokens", perCache);
    this.layout = new LRUCache("layout", perCache);
    this.wrapped = new LRUCache("wrapped", perCache);
    this.rendered = new LRUCache("rendered", perCache);
    this.turnCache = new LRUCache("turns", Math.max(perCache * 2, 256 * 1024));
    this.maxCacheBytes =
      this.tokens.maxBytes +
      this.layout.maxBytes +
      this.wrapped.maxBytes +
      this.rendered.maxBytes;
    this.cachePeakBytes = 0;
    this.work = {
      parsedLines: 0,
      tokenComputations: 0,
      layoutComputations: 0,
      wrappedComputations: 0,
      renderedComputations: 0,
      turnReads: 0,
      diskBytesRead: 0,
      diskBytesWritten: 0,
      windowTurns: 0,
    };

    this.dir = mkdtempSync(join(tmpdir(), "ozma-presentation-"));
    this.transcriptPath = join(this.dir, "transcript.otp");
    this.fd = openSync(this.transcriptPath, "w+");
    this.closed = false;
  }

  get turnCount() {
    return this.index.length;
  }

  updateCachePeak() {
    const total =
      this.tokens.bytes +
      this.layout.bytes +
      this.wrapped.bytes +
      this.rendered.bytes;
    const sumCaps =
      this.tokens.maxBytes +
      this.layout.maxBytes +
      this.wrapped.maxBytes +
      this.rendered.maxBytes;
    if (total > this.maxCacheBytes || total > sumCaps) {
      throw new Error("aggregate cache byte cap exceeded");
    }
    if (total > this.cachePeakBytes) this.cachePeakBytes = total;
  }

  appendTurn(input) {
    if (this.closed) throw new Error("host is closed");
    const turn = validateTurn(input, this.index.length);
    const payload = Buffer.from(
      JSON.stringify({
        turn: turn.turn,
        user: turn.user,
        assistant: turn.assistant,
      }),
      "utf8",
    );
    const header = Buffer.allocUnsafe(HEADER_BYTES);
    header.writeUInt32LE(RECORD_MAGIC, 0);
    header.writeUInt32LE(payload.length, 4);
    header.writeUInt32LE(crc32(payload), 8);
    const record = Buffer.concat([header, payload]);
    const byteOffset = this.fileBytes;
    const written = writeSync(this.fd, record, 0, record.length, byteOffset);
    if (written !== record.length) {
      throw new Error(`short transcript write at ${byteOffset}`);
    }
    this.fileBytes += record.length;
    this.work.diskBytesWritten += record.length;
    const lineCount = countLines(turn.assistant) + 1;
    const entry = {
      turn: turn.turn,
      byteOffset,
      byteLength: record.length,
      payloadOffset: byteOffset + HEADER_BYTES,
      payloadLength: payload.length,
      startGlobalLine: this.totalLines,
      lineCount,
    };
    this.index.push(entry);
    this.totalLines += lineCount;
    this.updateCachePeak();
  }

  readTurn(turnIndex) {
    if (this.closed) throw new Error("host is closed");
    if (!Number.isSafeInteger(turnIndex) || turnIndex < 0 || turnIndex >= this.index.length) {
      throw new RangeError("turn index out of range");
    }
    const key = String(turnIndex);
    const cached = this.turnCache.get(key);
    if (cached !== undefined) return cached;
    const entry = this.index[turnIndex];
    if (
      entry.byteOffset < 0 ||
      entry.byteLength < HEADER_BYTES ||
      entry.byteOffset + entry.byteLength > this.fileBytes
    ) {
      throw new Error(`corrupt transcript index for turn ${turnIndex}`);
    }
    const buffer = Buffer.allocUnsafe(entry.byteLength);
    const read = readSync(this.fd, buffer, 0, entry.byteLength, entry.byteOffset);
    this.work.turnReads += 1;
    this.work.diskBytesRead += read;
    if (read !== entry.byteLength) {
      throw new Error(`truncated transcript record for turn ${turnIndex}`);
    }
    const magic = buffer.readUInt32LE(0);
    const length = buffer.readUInt32LE(4);
    const checksum = buffer.readUInt32LE(8);
    if (magic !== RECORD_MAGIC) {
      throw new Error(`bad transcript magic for turn ${turnIndex}`);
    }
    if (length !== entry.payloadLength || length !== buffer.length - HEADER_BYTES) {
      throw new Error(`bad transcript length for turn ${turnIndex}`);
    }
    const payload = buffer.subarray(HEADER_BYTES);
    if (crc32(payload) !== checksum) {
      throw new Error(`transcript checksum mismatch for turn ${turnIndex}`);
    }
    let parsed;
    try {
      parsed = JSON.parse(payload.toString("utf8"));
    } catch (error) {
      throw new Error(`corrupt transcript JSON for turn ${turnIndex}: ${error.message}`);
    }
    if (
      parsed === null ||
      typeof parsed !== "object" ||
      parsed.turn !== turnIndex ||
      typeof parsed.user !== "string" ||
      typeof parsed.assistant !== "string"
    ) {
      throw new Error(`invalid transcript payload for turn ${turnIndex}`);
    }
    const record = {
      turn: parsed.turn,
      user: parsed.user,
      assistant: parsed.assistant,
    };
    const estimate =
      (record.user.length + record.assistant.length) * 2 + 256;
    this.turnCache.set(key, record, estimate);
    this.updateCachePeak();
    return record;
  }

  readLineWindow(turnIndex, localStart, localEnd) {
    const record = this.readTurn(turnIndex);
    const result = [];
    let assistantStart = localStart;
    let assistantCount = localEnd - localStart + 1;
    if (localStart === 0) {
      result.push({ localLine: 0, raw: `> ${record.user}`, kind: "user" });
      assistantStart = 0;
      assistantCount = localEnd; // local lines 1..localEnd => assistant 0..localEnd-1
    } else {
      assistantStart = localStart - 1;
    }
    if (assistantCount > 0) {
      const rawLines = sliceLines(record.assistant, assistantStart, assistantCount);
      const classified = classifyAssistantWindow(
        record.assistant,
        assistantStart,
        rawLines,
      );
      let localLine = localStart === 0 ? 1 : localStart;
      for (const item of classified) {
        result.push({ localLine, raw: item.raw, kind: item.kind });
        localLine += 1;
      }
    }
    this.work.parsedLines += result.length;
    return result;
  }

  lineGeometry(raw, kind) {
    const prefix = `${this.cols}:${this.tabWidth}:`;
    const layoutKey = `${prefix}${raw}`;
    const segments = this.layout.getOrCompute(
      layoutKey,
      (key, value) => key.length * 2 + 16 + value.length * 24,
      () => {
        this.work.layoutComputations += 1;
        return wrapSegments(raw, this.cols, this.tabWidth);
      },
    );
    const wrappedKey = `${prefix}${kind}:${raw}`;
    const wrappedRows = this.wrapped.getOrCompute(
      wrappedKey,
      (key, value) => {
        let chars = 0;
        for (const row of value) chars += row.plain.length;
        return key.length * 2 + 16 + chars * 2 + value.length * 16;
      },
      () => {
        this.work.wrappedComputations += 1;
        return segments.map((segment) => {
          const expanded = expandSlice(
            raw,
            segment.start,
            segment.end,
            this.tabWidth,
          );
          return {
            plain: expanded.text,
            width: expanded.width,
            start: segment.start,
            end: segment.end,
          };
        });
      },
    );
    const tokenKey = `${kind}:${raw}`;
    const tokens = this.tokens.getOrCompute(
      tokenKey,
      (key, value) => key.length * 2 + 16 + value.length * 24,
      () => {
        this.work.tokenComputations += 1;
        if (kind === "code") return tokenizeLine(raw);
        return plainTokens(kind, raw.length);
      },
    );
    return { segments, wrappedRows, tokens };
  }

  renderLineRow(raw, kind, geometry, rowIndex) {
    const key = `${this.cols}:${this.tabWidth}:${kind}:${rowIndex}:${raw}`;
    const segment = geometry.segments[rowIndex];
    return this.rendered.getOrCompute(
      key,
      (cacheKey, value) => cacheKey.length * 2 + 16 + value.length * 2,
      () => {
        this.work.renderedComputations += 1;
        return renderRow(
          raw,
          geometry.tokens,
          segment,
          this.tabWidth,
          true,
        ).text;
      },
    );
  }

  scrollTo(turnIndex, lineIndex) {
    const { turn, line } = normalizeScrollArgs(
      this.index.length,
      turnIndex,
      lineIndex,
    );
    const entry = this.index[turn];
    const localLine = Math.min(line, entry.lineCount - 1);
    const startGlobalLine = entry.startGlobalLine + localLine;
    return this.viewportAt(turn, localLine, startGlobalLine);
  }

  scrollGlobal(globalLine) {
    const clamped = normalizeGlobalLine(this.totalLines, globalLine);
    let low = 0;
    let high = this.index.length - 1;
    while (low < high) {
      const mid = Math.floor((low + high + 1) / 2);
      if (this.index[mid].startGlobalLine <= clamped) low = mid;
      else high = mid - 1;
    }
    const entry = this.index[low];
    const localLine = clamped - entry.startGlobalLine;
    return this.viewportAt(low, localLine, clamped);
  }

  viewportAt(turnIndex, localLine, startGlobalLine) {
    const viewportRows = [];
    let currentTurn = turnIndex;
    let currentLocal = localLine;
    let turnsTouched = 0;
    while (viewportRows.length < this.rows && currentTurn < this.index.length) {
      const entry = this.index[currentTurn];
      const available = entry.lineCount - currentLocal;
      const remainingRows = this.rows - viewportRows.length;
      const windowCount = Math.min(
        available,
        remainingRows + this.readAheadLines,
      );
      const window = this.readLineWindow(
        currentTurn,
        currentLocal,
        currentLocal + windowCount - 1,
      );
      turnsTouched += 1;
      for (const item of window) {
        const geometry = this.lineGeometry(item.raw, item.kind);
        const rowsInLine = geometry.wrappedRows.length;
        for (let rowIndex = 0; rowIndex < rowsInLine; rowIndex += 1) {
          if (viewportRows.length >= this.rows) continue;
          const renderedText = this.renderLineRow(
            item.raw,
            item.kind,
            geometry,
            rowIndex,
          );
          viewportRows.push(
            makeViewportRow(
              currentTurn,
              item.localLine,
              rowIndex,
              rowsInLine,
              item.kind,
              geometry.wrappedRows[rowIndex],
              renderedText,
            ),
          );
        }
      }
      if (viewportRows.length >= this.rows) break;
      currentTurn += 1;
      currentLocal = 0;
    }
    this.work.windowTurns += turnsTouched;
    this.updateCachePeak();
    return buildViewport(
      turnIndex,
      localLine,
      startGlobalLine,
      this.totalLines,
      this.rows,
      this.cols,
      viewportRows,
    );
  }

  cacheStats() {
    const caches = {
      tokens: this.tokens.stats(),
      layout: this.layout.stats(),
      wrapped: this.wrapped.stats(),
      rendered: this.rendered.stats(),
    };
    const totalBytes =
      this.tokens.bytes +
      this.layout.bytes +
      this.wrapped.bytes +
      this.rendered.bytes;
    return {
      caches,
      turnCache: this.turnCache.stats(),
      totalBytes,
      peakTotalBytes: this.cachePeakBytes,
      maxCacheBytes: this.maxCacheBytes,
      readAheadLines: this.readAheadLines,
      readAheadTurns: this.readAheadTurns,
      work: { ...this.work },
    };
  }

  diskStats() {
    return {
      transcriptBytes: this.fileBytes,
      recordCount: this.index.length,
      indexEntries: this.index.length,
      firstIndex: this.index.slice(0, 2).map((entry) => ({ ...entry })),
      lastIndex: this.index.slice(-1).map((entry) => ({ ...entry })),
      reads: this.work.turnReads,
      bytesRead: this.work.diskBytesRead,
      bytesWritten: this.work.diskBytesWritten,
    };
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    try {
      if (this.fd !== null) {
        try {
          fsyncSync(this.fd);
        } catch {
          // Closing is best-effort after a failed run.
        }
        closeSync(this.fd);
        this.fd = null;
      }
    } finally {
      rmSync(this.dir, { recursive: true, force: true });
    }
  }
}
