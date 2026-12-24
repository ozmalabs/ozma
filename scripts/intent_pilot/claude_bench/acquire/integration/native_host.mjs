// Native-backed virtualized transcript host. Each serialized turn is appended
// to the persistent Rust mmap session_store addon as one framed record. The JS
// side keeps only a small byte-offset/line index per turn (also persisted as a
// sidecar for fresh-process resume) and lazily reads only viewport/read-ahead
// turns through the addon read API, never holding the full decoded transcript.
// Derived line caches are the same byte-capped LRUs used by OptimizedHost.

import { createRequire } from "node:module";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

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
} from "../presentation/core.mjs";
import { LRUCache } from "../presentation/lru.mjs";

const require = createRequire(import.meta.url);
const HERE = dirname(fileURLToPath(import.meta.url));
const addon = require(resolve(HERE, "..", "session_store", "index.cjs"));
const READ_AHEAD_LINES = 16;
const READ_AHEAD_TURNS = 2;
const DEFAULT_CACHE_BYTES = 128 * 1024;
const INDEX_VERSION = 1;

function readIndexSidecar(indexPath, records) {
  if (!existsSync(indexPath)) {
    if (records === 0) return { entries: [], totalLines: 0 };
    throw new Error(`native index sidecar missing for ${records} records: ${indexPath}`);
  }
  let parsed;
  try {
    parsed = JSON.parse(require("node:fs").readFileSync(indexPath, "utf8"));
  } catch (error) {
    throw new Error(`corrupt native index sidecar: ${error.message}`);
  }
  if (
    parsed === null ||
    typeof parsed !== "object" ||
    parsed.version !== INDEX_VERSION ||
    !Array.isArray(parsed.entries)
  ) {
    throw new Error("corrupt native index sidecar: bad header");
  }
  if (parsed.entries.length !== records) {
    throw new Error(
      `native index sidecar has ${parsed.entries.length} entries but transcript has ${records} records`,
    );
  }
  let totalLines = 0;
  const entries = [];
  for (let i = 0; i < parsed.entries.length; i += 1) {
    const entry = parsed.entries[i];
    if (
      entry === null ||
      typeof entry !== "object" ||
      entry.turn !== i ||
      entry.startGlobalLine !== totalLines ||
      !Number.isSafeInteger(entry.lineCount) ||
      entry.lineCount <= 0
    ) {
      throw new Error(`corrupt native index sidecar entry ${i}`);
    }
    entries.push({
      turn: i,
      startGlobalLine: totalLines,
      lineCount: entry.lineCount,
    });
    totalLines += entry.lineCount;
  }
  if (parsed.totalLines !== totalLines) {
    throw new Error("corrupt native index sidecar: totalLines mismatch");
  }
  return { entries, totalLines };
}

export class NativeHost {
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
    this.readAheadLines = READ_AHEAD_LINES;
    this.readAheadTurns = READ_AHEAD_TURNS;
    this.persistent = typeof options.path === "string" && options.path.length > 0;
    this.closed = false;
    this.handle = null;
    this.dir = null;
    if (this.persistent) {
      this.transcriptPath = resolve(options.path);
      mkdirSync(dirname(this.transcriptPath), { recursive: true });
    } else {
      this.dir = mkdtempSync(join(options.tempRoot ?? tmpdir(), "ozma-native-"));
      this.transcriptPath = join(this.dir, "transcript.ozst");
    }
    this.checkpointPath = `${this.transcriptPath}.checkpoint`;
    this.indexPath = `${this.transcriptPath}.index.json`;
    const existed =
      existsSync(this.transcriptPath) && statSync(this.transcriptPath).size > 0;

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
      addonAppends: 0,
    };
    let opened = false;
    try {
      this.handle = addon.open(this.transcriptPath);
      opened = true;
      const records = addon.count(this.handle);
      const loaded = readIndexSidecar(this.indexPath, records);
      this.index = loaded.entries;
      this.totalLines = loaded.totalLines;
      this.existed = existed;
      this.initialRecords = records;
      this.initialTurnReads = 0;
    } catch (error) {
      if (opened && this.handle !== null) {
        try {
          addon.close(this.handle);
        } catch {
          // Best-effort cleanup after failed open.
        }
        this.handle = null;
      }
      if (this.dir !== null) {
        rmSync(this.dir, { recursive: true, force: true });
        this.dir = null;
      }
      throw error;
    }
  }

  get turnCount() {
    return this.index.length;
  }

  writeIndexSidecar() {
    const tmp = `${this.indexPath}.tmp-${process.pid}`;
    writeFileSync(
      tmp,
      JSON.stringify({
        version: INDEX_VERSION,
        totalLines: this.totalLines,
        entries: this.index,
      }),
      "utf8",
    );
    renameSync(tmp, this.indexPath);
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
    if (this.closed || this.handle === null) throw new Error("host is closed");
    const turn = validateTurn(input, this.index.length);
    const payload = JSON.stringify({
      turn: turn.turn,
      user: turn.user,
      assistant: turn.assistant,
    });
    const seq = addon.append(this.handle, payload);
    if (seq !== this.index.length) {
      throw new Error(`unexpected session_store sequence ${seq}`);
    }
    this.work.addonAppends += 1;
    this.work.diskBytesWritten += Buffer.byteLength(payload, "utf8");
    const lineCount = countLines(turn.assistant) + 1;
    this.index.push({
      turn: turn.turn,
      startGlobalLine: this.totalLines,
      lineCount,
    });
    this.totalLines += lineCount;
    this.writeIndexSidecar();
    this.updateCachePeak();
  }

  readTurn(turnIndex) {
    if (this.closed || this.handle === null) throw new Error("host is closed");
    if (!Number.isSafeInteger(turnIndex) || turnIndex < 0 || turnIndex >= this.index.length) {
      throw new RangeError("turn index out of range");
    }
    const key = String(turnIndex);
    const cached = this.turnCache.get(key);
    if (cached !== undefined) return cached;
    const raw = addon.read(this.handle, turnIndex);
    this.work.turnReads += 1;
    this.work.diskBytesRead += Buffer.byteLength(raw, "utf8");
    let parsed;
    try {
      parsed = JSON.parse(raw);
    } catch (error) {
      throw new Error(`corrupt stored turn ${turnIndex}: ${error.message}`);
    }
    if (
      parsed === null ||
      typeof parsed !== "object" ||
      parsed.turn !== turnIndex ||
      typeof parsed.user !== "string" ||
      typeof parsed.assistant !== "string"
    ) {
      throw new Error(`invalid stored turn ${turnIndex}`);
    }
    const record = {
      turn: parsed.turn,
      user: parsed.user,
      assistant: parsed.assistant,
    };
    const estimate = (record.user.length + record.assistant.length) * 2 + 256;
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
      assistantCount = localEnd;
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
    if (this.closed) throw new Error("host is closed");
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
    if (this.closed) throw new Error("host is closed");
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
    const storeStats = this.handle === null ? null : JSON.parse(addon.stats(this.handle));
    let firstMeta = null;
    let lastMeta = null;
    if (this.handle !== null && this.index.length > 0) {
      const first = JSON.parse(addon.meta(this.handle, 0));
      const last = JSON.parse(addon.meta(this.handle, this.index.length - 1));
      firstMeta = {
        seq: first.seq,
        offset: first.offset,
        length: first.length,
        sha256: first.sha256,
      };
      lastMeta = {
        seq: last.seq,
        offset: last.offset,
        length: last.length,
        sha256: last.sha256,
      };
    }
    return {
      kind: "session_store_mmap",
      transcriptPath: this.transcriptPath,
      checkpointPath: this.checkpointPath,
      indexPath: this.indexPath,
      persistent: this.persistent,
      transcriptBytes: storeStats ? storeStats.bytes : null,
      recordCount: this.index.length,
      indexEntries: this.index.length,
      firstIndex: firstMeta,
      lastIndex: lastMeta,
      reads: this.work.turnReads,
      addonReadBytes: this.work.diskBytesRead,
      payloadBytesWritten: this.work.diskBytesWritten,
      storeStats,
      sidecarBytes: existsSync(this.indexPath) ? statSync(this.indexPath).size : 0,
      initialRecords: this.initialRecords ?? null,
      existingOnOpen: this.existed ?? null,
    };
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    try {
      if (this.handle !== null) {
        try {
          addon.close(this.handle);
        } finally {
          this.handle = null;
        }
      }
    } finally {
      if (this.dir !== null) {
        rmSync(this.dir, { recursive: true, force: true });
        this.dir = null;
      }
    }
  }
}
