// Owned tests: Unicode edge cases, parity, cache bounds/eviction and negative controls.

import {
  closeSync,
  openSync,
  readSync,
  truncateSync,
  writeSync,
} from "node:fs";

import { BaselineHost } from "./baseline.mjs";
import {
  canonicalViewport,
  charWidth,
  digestViewports,
  layoutLine,
  normalizeScrollArgs,
} from "./core.mjs";
import { LRUCache } from "./lru.mjs";
import { OptimizedHost, READ_AHEAD_LINES } from "./optimized.mjs";
import { referenceViewport } from "./reference.mjs";
import { makeTurn, userLine } from "./workload.mjs";

const results = [];

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

function assertEqual(actual, expected, message) {
  if (actual !== expected) {
    throw new Error(`${message}: expected ${String(expected)}, got ${String(actual)}`);
  }
}

function assertThrows(fn, pattern, message) {
  let thrown = null;
  try {
    fn();
  } catch (error) {
    thrown = error;
  }
  assert(thrown !== null, `${message}: expected an exception`);
  if (pattern) {
    assert(pattern.test(String(thrown.message)), `${message}: unexpected error ${thrown.message}`);
  }
}

function test(name, fn) {
  try {
    const detail = fn();
    results.push({ name, ok: true, detail: detail ?? null });
  } catch (error) {
    results.push({
      name,
      ok: false,
      error: String(error && error.stack ? error.stack : error),
    });
  }
}

function jsonEqual(left, right) {
  return JSON.stringify(left) === JSON.stringify(right);
}

const EDGE_TURNS = [
  {
    turn: 0,
    user: "CTXMARK_0000 漢字 e\u0301 ✨",
    assistant: [
      "plain line with 漢字 and emoji 😀",
      "",
      "\tindented\twith\ttabs",
      `long-${"x".repeat(180)}`,
      "composing e\u0301 \u200b\u200d\ufe0f invisible",
      "👨‍👩‍👧‍👦 family",
      "",
      "ENDREPLY0000",
    ].join("\n"),
  },
  {
    turn: 1,
    user: "tab\tuser",
    assistant: [
      "```ts",
      'const 漢字 = "emoji 👨‍👩‍👧‍👦";',
      "\tconst x = 1; // comment",
      "",
      `const long = "${"y".repeat(140)}";`,
      "function f(a) { return `tpl ${a}`; }",
      "```",
      "",
      "after \t prose 漢字",
      "ENDREPLY0001",
    ].join("\n"),
  },
  {
    turn: 2,
    user: "empty-lines",
    assistant: [
      "",
      "",
      "```ts",
      "",
      "\t\u0301\u200b\ufe0f",
      "```",
      "",
      "",
      "ENDREPLY0002",
    ].join("\n"),
  },
  {
    turn: 3,
    user: "",
    assistant: "",
  },
];

test("unicode-width-and-layout-metrics", () => {
  assertEqual(charWidth(0x6f22), 2, "CJK width");
  assertEqual(charWidth(0x1f600), 2, "emoji width");
  assertEqual(charWidth(0x0301), 0, "combining width");
  assertEqual(charWidth(0x200b), 0, "zero-width space");
  assertEqual(charWidth(0x200d), 0, "zero-width joiner");
  assertEqual(charWidth(0xfe0f), 0, "variation selector");
  assertEqual(charWidth(0x09, 3, 8), 5, "tab stop");
  const empty = layoutLine("", 10);
  assertEqual(empty.rows.length, 1, "empty line row count");
  assertEqual(empty.rows[0].width, 0, "empty line width");
  assertEqual(empty.rows[0].plain, "", "empty line text");
  const wrapped = layoutLine("abcd", 2);
  assertEqual(wrapped.rows.length, 2, "basic wrap rows");
  assertEqual(wrapped.rows.map((row) => row.width).join(","), "2,2", "basic wrap widths");
  const wide = layoutLine("ab漢", 3);
  assertEqual(wide.rows.length, 2, "wide boundary rows");
  assertEqual(wide.rows[0].plain, "ab", "wide boundary first plain");
  assertEqual(wide.rows[1].plain, "漢", "wide boundary second plain");
  assertEqual(wide.rows[1].width, 2, "wide boundary second width");
  const tab = layoutLine("\t", 10, 8);
  assertEqual(tab.rows.length, 1, "tab rows");
  assertEqual(tab.rows[0].plain, "        ", "tab expansion");
  assertEqual(tab.rows[0].width, 8, "tab width");
  const tabWrap = layoutLine("a\tb", 8, 8);
  assertEqual(tabWrap.rows.length, 2, "tab wrap rows");
  assertEqual(tabWrap.rows[0].plain, "a       ", "tab wrap first");
  assertEqual(tabWrap.rows[1].plain, "b", "tab wrap second");
  const invisible = layoutLine("e\u0301\u200b\ufe0f", 4);
  assertEqual(invisible.width, 1, "invisible width sum");
  assertEqual(invisible.rows[0].plain, "e\u0301\u200b\ufe0f", "invisible preserved");
  return { cases: 16 };
});

test("edge-case-parity-baseline-optimized", () => {
  const configs = [
    { rows: 3, cols: 1, tabWidth: 8 },
    { rows: 7, cols: 2, tabWidth: 4 },
    { rows: 5, cols: 7, tabWidth: 8 },
    { rows: 20, cols: 10, tabWidth: 8 },
    { rows: 40, cols: 80, tabWidth: 8 },
    { rows: 40, cols: 120, tabWidth: 8 },
  ];
  let comparisons = 0;
  for (const config of configs) {
    const baseline = new BaselineHost(config);
    const optimized = new OptimizedHost(config);
    try {
      for (const turn of EDGE_TURNS) {
        baseline.appendTurn(turn);
        optimized.appendTurn(turn);
        assertEqual(baseline.totalLines, optimized.totalLines, "total lines after append");
      }
      for (let turnIndex = 0; turnIndex < EDGE_TURNS.length; turnIndex += 1) {
        const turnRecord = baseline.turns[turnIndex];
        const lines = new Set([
          0,
          1,
          Math.floor(turnRecord.lineCount / 2),
          Math.max(0, turnRecord.lineCount - 1),
          turnRecord.lineCount + 100,
        ]);
        for (const localLine of lines) {
          const baselineViewport = baseline.scrollTo(turnIndex, localLine);
          const optimizedViewport = optimized.scrollTo(turnIndex, localLine);
          assert(
            jsonEqual(canonicalViewport(baselineViewport), canonicalViewport(optimizedViewport)),
            `viewport mismatch at ${JSON.stringify({ config, turnIndex, localLine })}`,
          );
          assert(
            baselineViewport.lines.length <= config.rows,
            "viewport exceeded row bound",
          );
          assert(
            baselineViewport.text.split("\n").length === baselineViewport.lines.length ||
              baselineViewport.lines.length === 0,
            "viewport text row count mismatch",
          );
          for (const row of baselineViewport.lines) {
            assertEqual(row.width, row.cells, "row width/cells");
            assertEqual(row.width, row.width, "row width");
          }
          comparisons += 1;
        }
      }
      const globals = [0, 1, Math.floor(baseline.totalLines / 2), baseline.totalLines - 1, baseline.totalLines + 50];
      for (const globalLine of globals) {
        const baselineViewport = baseline.scrollGlobal(globalLine);
        const optimizedViewport = optimized.scrollGlobal(globalLine);
        assert(
          jsonEqual(canonicalViewport(baselineViewport), canonicalViewport(optimizedViewport)),
          `global viewport mismatch at ${JSON.stringify({ config, globalLine })}`,
        );
        comparisons += 1;
      }
    } finally {
      baseline.close();
      optimized.close();
    }
  }
  return { configs: configs.length, comparisons };
});

test("reference-parity-workload", () => {
  const lines = 40;
  const turnCount = 3;
  const configs = [
    { rows: 40, cols: 120 },
    { rows: 5, cols: 17 },
  ];
  let comparisons = 0;
  for (const config of configs) {
    const baseline = new BaselineHost(config);
    const optimized = new OptimizedHost(config);
    try {
      for (let turn = 0; turn < turnCount; turn += 1) {
        const value = makeTurn(turn, lines);
        baseline.appendTurn(value);
        optimized.appendTurn(value);
      }
      const positions = [
        [0, 0],
        [0, 1],
        [1, 0],
        [1, 1],
        [1, 2],
        [1, 2 + Math.floor(lines / 2)],
        [1, lines + 2],
        [2, lines + 3],
        [2, 999999],
      ];
      for (const [turn, line] of positions) {
        const baselineViewport = baseline.scrollTo(turn, line);
        const optimizedViewport = optimized.scrollTo(turn, line);
        const reference = referenceViewport({
          turnCount,
          lines,
          rows: config.rows,
          cols: config.cols,
          tabWidth: 8,
          turn,
          line,
        });
        assert(
          jsonEqual(canonicalViewport(baselineViewport), canonicalViewport(reference)),
          `baseline/reference mismatch ${JSON.stringify({ config, turn, line })}`,
        );
        assert(
          jsonEqual(canonicalViewport(optimizedViewport), canonicalViewport(reference)),
          `optimized/reference mismatch ${JSON.stringify({ config, turn, line })}`,
        );
        digestViewports([baselineViewport, optimizedViewport]);
        comparisons += 1;
      }
    } finally {
      baseline.close();
      optimized.close();
    }
  }
  return { comparisons };
});

test("lru-cache-bound-and-eviction", () => {
  assertThrows(() => new LRUCache("x", 0), /RangeError|positive/, "zero cap rejected");
  assertThrows(() => new LRUCache("x", -1), /positive/, "negative cap rejected");
  assertThrows(() => new LRUCache("x", 1.5), /positive/, "fractional cap rejected");
  assertThrows(() => new LRUCache("", 10), /non-empty/, "empty name rejected");
  const cache = new LRUCache("unit", 10);
  assertThrows(() => cache.set("a", 1, -1), /non-negative/, "negative bytes rejected");
  cache.set("a", "A", 4);
  cache.set("b", "B", 4);
  assertEqual(cache.get("a"), "A", "LRU hit a");
  cache.set("c", "C", 4);
  assertEqual(cache.has("a"), true, "recently used a retained");
  assertEqual(cache.has("b"), false, "least recently used b evicted");
  assertEqual(cache.bytes, 8, "bytes after eviction");
  assert(cache.peakBytes <= cache.maxBytes, "peak exceeds cap");
  assertEqual(cache.set("huge", "x", 11), false, "oversized refused");
  assertEqual(cache.oversized, 1, "oversized counter");
  assert(cache.bytes <= cache.maxBytes, "bytes exceed cap after oversized");
  const stats = cache.stats();
  assert(stats.hits >= 1 && stats.misses >= 0 && stats.evictions >= 1, "stats tracked");
  return { bytes: stats.bytes, peakBytes: stats.peakBytes, evictions: stats.evictions };
});

test("host-cache-bounds-hits-and-eviction", () => {
  const hitBaseline = new BaselineHost({ rows: 5, cols: 40 });
  const hitOptimized = new OptimizedHost({ rows: 5, cols: 40, cacheBytes: 128 * 1024 });
  try {
    for (let turn = 0; turn < 3; turn += 1) {
      const value = makeTurn(turn, 30);
      hitBaseline.appendTurn(value);
      hitOptimized.appendTurn(value);
    }
    const first = hitOptimized.scrollTo(1, 4);
    const second = hitOptimized.scrollTo(1, 4);
    assert(jsonEqual(canonicalViewport(first), canonicalViewport(second)), "repeat scroll mismatch");
    const hitStats = hitOptimized.cacheStats();
    for (const name of ["tokens", "layout", "wrapped", "rendered"]) {
      const cache = hitStats.caches[name];
      assert(cache.hits > 0, `${name} expected hits`);
      assert(cache.misses > 0, `${name} expected misses`);
      assert(cache.peakBytes <= cache.maxBytes, `${name} peak exceeds max`);
      assert(cache.bytes <= cache.maxBytes, `${name} bytes exceed max`);
    }
    assert(hitStats.totalBytes <= hitStats.maxCacheBytes, "aggregate bytes exceed cap");
    assert(hitStats.peakTotalBytes <= hitStats.maxCacheBytes, "aggregate peak exceeds cap");
  } finally {
    hitBaseline.close();
    hitOptimized.close();
  }
  const evictBaseline = new BaselineHost({ rows: 8, cols: 50 });
  const evictOptimized = new OptimizedHost({ rows: 8, cols: 50, cacheBytes: 1024 });
  try {
    for (let turn = 0; turn < 4; turn += 1) {
      const value = makeTurn(turn, 40);
      evictBaseline.appendTurn(value);
      evictOptimized.appendTurn(value);
    }
    for (let position = 0; position < 30; position += 1) {
      const turn = position % 4;
      const line = 2 + ((position * 17) % 35);
      const baselineViewport = evictBaseline.scrollTo(turn, line);
      const optimizedViewport = evictOptimized.scrollTo(turn, line);
      assert(
        jsonEqual(canonicalViewport(baselineViewport), canonicalViewport(optimizedViewport)),
        "eviction scroll parity",
      );
    }
    const cacheStats = evictOptimized.cacheStats();
    let totalEvictions = 0;
    for (const name of ["tokens", "layout", "wrapped", "rendered"]) {
      const cache = cacheStats.caches[name];
      totalEvictions += cache.evictions;
      assert(cache.peakBytes <= cache.maxBytes, `${name} eviction peak exceeds max`);
      assert(cache.bytes <= cache.maxBytes, `${name} eviction bytes exceed max`);
    }
    assert(totalEvictions > 0, "expected host cache evictions");
    assert(cacheStats.totalBytes <= cacheStats.maxCacheBytes, "eviction aggregate cap");
    assert(cacheStats.peakTotalBytes <= cacheStats.maxCacheBytes, "eviction aggregate peak cap");
    assert(
      cacheStats.work.parsedLines <= 30 * (8 + READ_AHEAD_LINES),
      "read-ahead parsed more than bounded work",
    );
    return {
      totalEvictions,
      totalBytes: cacheStats.totalBytes,
      peakTotalBytes: cacheStats.peakTotalBytes,
      maxCacheBytes: cacheStats.maxCacheBytes,
    };
  } finally {
    evictBaseline.close();
    evictOptimized.close();
  }
});

test("negative-input-validation", () => {
  assertThrows(() => new BaselineHost({ rows: 0 }), /positive/, "baseline rows");
  assertThrows(() => new BaselineHost({ cols: -2 }), /positive/, "baseline cols");
  assertThrows(() => new OptimizedHost({ tabWidth: 1.5 }), /positive/, "optimized tabWidth");
  assertThrows(() => new OptimizedHost({ cacheBytes: 0 }), /positive/, "optimized cacheBytes");
  for (const Host of [BaselineHost, OptimizedHost]) {
    const host = new Host();
    try {
      assertThrows(() => host.scrollTo(0, 0), /empty host/, "empty scroll");
      assertThrows(() => host.appendTurn(null), /object/, "null turn");
      assertThrows(() => host.appendTurn({ turn: 1, user: "u", assistant: "a" }), /sequential/, "wrong turn");
      assertThrows(() => host.appendTurn({ turn: 0, user: 1, assistant: "a" }), /strings/, "bad user type");
      host.appendTurn({ turn: 0, user: "u", assistant: "a\nb" });
      assertThrows(() => host.appendTurn({ turn: 0, user: "u", assistant: "a" }), /sequential/, "duplicate turn");
      assertThrows(() => host.scrollTo(-1, 0), /integer|turn/, "negative turn");
      assertThrows(() => host.scrollTo(9, 0), /integer|turn/, "out of range turn");
      assertThrows(() => host.scrollTo(NaN, 0), /integer|turn/, "NaN turn");
      assertThrows(() => host.scrollTo(0, -1), /line/, "negative line");
      assertThrows(() => host.scrollTo(0, NaN), /line/, "NaN line");
      assertThrows(() => host.scrollTo(0, 1.5), /line/, "fractional line");
      assertThrows(() => host.scrollGlobal(-1), /line/, "negative global line");
      assert(host.scrollTo(0, 999999).lines.length >= 1, "large line clamps");
    } finally {
      host.close();
    }
  }
  return { hosts: 2 };
});

test("optimized-disk-and-cache-negative-controls", () => {
  function withHost(fn) {
    const host = new OptimizedHost({ rows: 4, cols: 30 });
    try {
      host.appendTurn(makeTurn(0, 20));
      host.appendTurn(makeTurn(1, 20));
      return fn(host);
    } finally {
      host.close();
    }
  }
  withHost((host) => {
    const fd = openSync(host.transcriptPath, "r+");
    try {
      const entry = host.index[1];
      const buffer = Buffer.alloc(1);
      readSync(fd, buffer, 0, 1, entry.payloadOffset + 20);
      buffer[0] ^= 0x01;
      writeSync(fd, buffer, 0, 1, entry.payloadOffset + 20);
    } finally {
      closeSync(fd);
    }
    host.turnCache.delete("1");
    assertThrows(() => host.scrollTo(1, 0), /checksum mismatch/, "checksum corruption");
  });
  withHost((host) => {
    const fd = openSync(host.transcriptPath, "r+");
    try {
      const buffer = Buffer.alloc(4);
      buffer.writeUInt32LE(0, 0);
      writeSync(fd, buffer, 0, 4, host.index[0].byteOffset);
    } finally {
      closeSync(fd);
    }
    host.turnCache.delete("0");
    assertThrows(() => host.scrollTo(0, 0), /bad transcript magic/, "magic corruption");
  });
  withHost((host) => {
    truncateSync(host.transcriptPath, host.fileBytes - 5);
    host.turnCache.delete("1");
    assertThrows(() => host.scrollTo(1, 0), /truncated|corrupt/, "truncated record");
  });
  withHost((host) => {
    host.index[1].byteOffset = host.fileBytes + 100;
    host.turnCache.delete("1");
    assertThrows(() => host.scrollTo(1, 0), /corrupt transcript index/, "bad index offset");
  });
  withHost((host) => {
    host.close();
    assertThrows(() => host.appendTurn(makeTurn(2, 5)), /closed/, "append after close");
    assertThrows(() => host.scrollTo(0, 0), /closed/, "read after close");
    host.close();
  });
  return { controls: 5 };
});

test("workload-determinism", () => {
  const a = makeTurn(7, 12);
  const b = makeTurn(7, 12);
  assert(jsonEqual(a, b), "generated turn not deterministic");
  assert(userLine(7).includes("CTXMARK_0007"), "user marker shape");
  assert(a.assistant.startsWith("```ts\n"), "code block shape");
  assert(a.assistant.endsWith("ENDREPLY0007"), "end marker shape");
  assert(makeTurn(0, 12).assistant === "ENDREPLY0000", "turn zero shape");
  assertEqual(READ_AHEAD_LINES, 16, "read-ahead bound");
  return { turns: 1 };
});

test("scroll-arg-normalization", () => {
  assertEqual(normalizeScrollArgs(3, 2, 5).turn, 2, "normalized turn");
  assertThrows(() => normalizeScrollArgs(0, 0, 0), /empty host/, "empty normalized");
  return { ok: true };
});

const failed = results.filter((entry) => !entry.ok);
const summary = {
  schema: "ozma.claude_bench.acquire.presentation.tests/1",
  runtime: process.versions.bun ? `bun-${process.versions.bun}` : `node-${process.version}`,
  passed: results.length - failed.length,
  failed: failed.length,
  results,
};
const outputIndex = process.argv.indexOf("--output");
if (outputIndex !== -1) {
  const { writeFileSync } = await import("node:fs");
  writeFileSync(process.argv[outputIndex + 1], `${JSON.stringify(summary, null, 2)}\n`);
}
console.log(`${summary.runtime}: ${summary.passed} passed, ${summary.failed} failed`);
for (const entry of failed) console.error(`FAIL ${entry.name}\n${entry.error}`);
if (failed.length > 0) process.exitCode = 1;
