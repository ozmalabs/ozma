// One measurement process. Spawned separately for baseline/optimized and Node/Bun.

import { writeFileSync } from "node:fs";

import { BaselineHost } from "./baseline.mjs";
import {
  canonicalViewport,
  digestViewports,
  readSmapsRollup,
  timingStats,
} from "./core.mjs";
import { OptimizedHost, READ_AHEAD_LINES } from "./optimized.mjs";
import { referenceViewport } from "./reference.mjs";
import { makeTurn } from "./workload.mjs";

function parseArgs(argv) {
  const args = {};
  for (let i = 0; i < argv.length; i += 1) {
    const token = argv[i];
    if (!token.startsWith("--")) continue;
    const key = token.slice(2);
    const value = argv[i + 1];
    if (value === undefined || value.startsWith("--")) {
      args[key] = true;
    } else {
      args[key] = value;
      i += 1;
    }
  }
  return args;
}

const args = parseArgs(process.argv.slice(2));
const hostName = args.host ?? "baseline";
if (hostName !== "baseline" && hostName !== "optimized") {
  throw new Error("--host must be baseline or optimized");
}
const turns = Number(args.turns ?? 650);
const lines = Number(args.lines ?? 1000);
const rows = Number(args.rows ?? 40);
const cols = Number(args.cols ?? 120);
const tabWidth = 8;
if (![turns, lines, rows, cols].every((value) => Number.isSafeInteger(value) && value >= 0)) {
  throw new Error("invalid numeric configuration");
}
if (rows <= 0 || cols <= 0) throw new Error("rows and cols must be positive");
const outputPath = args.output;
if (!outputPath) throw new Error("--output is required");
if (typeof globalThis.gc !== "function") {
  throw new Error("run with --expose-gc so live heap is measured after gc()");
}

const isBun = typeof globalThis.Bun !== "undefined";
const runtime = isBun ? "bun" : "node";
const runtimeVersion = isBun ? globalThis.Bun.version : process.version;
const Host = hostName === "baseline" ? BaselineHost : OptimizedHost;

function nowMs() {
  return Number(process.hrtime.bigint()) / 1e6;
}

function round(value, places = 3) {
  const factor = 10 ** places;
  return Math.round(value * factor) / factor;
}

function sampleMemory() {
  globalThis.gc();
  const smaps = readSmapsRollup();
  globalThis.gc();
  const usage = process.memoryUsage();
  return {
    rss_kib: smaps.rss_kib,
    pss_kib: smaps.pss_kib,
    pss_anon_kib: smaps.pss_anon_kib,
    pss_file_kib: smaps.pss_file_kib,
    heap_used_bytes: usage.heapUsed,
    heap_total_bytes: usage.heapTotal,
    external_bytes: usage.external,
    array_buffers_bytes: usage.arrayBuffers,
    memory_rss_bytes: usage.rss,
    heap_used_mib: round(usage.heapUsed / 1048576, 3),
    heap_total_mib: round(usage.heapTotal / 1048576, 3),
    pss_mib: round(smaps.pss_kib / 1024, 3),
    rss_mib: round(smaps.rss_kib / 1024, 3),
  };
}

function turnLineCount(turn, lineCount) {
  return turn === 0 ? 2 : lineCount + 4;
}

function samplePositions(turnCount, lineCount) {
  if (turnCount === 0) return [];
  const last = turnCount - 1;
  const mid = Math.floor(last / 2);
  const positions = [
    { turn: 0, line: 0 },
    { turn: 0, line: 999999 },
    { turn: last, line: 0 },
    { turn: last, line: 1 },
    { turn: last, line: 2 + Math.floor(lineCount / 2) },
    { turn: last, line: lineCount + 2 },
    { turn: last, line: 999999 },
    { turn: mid, line: Math.min(500, turnLineCount(mid, lineCount)) },
    { turn: Math.max(0, last - 1), line: 1 },
  ];
  return positions;
}

function sweepPositions(turnCount, lineCount) {
  if (turnCount === 0) return [];
  const positions = [];
  for (let k = 0; k < 24; k += 1) {
    const turn = (k * 73 + 11) % turnCount;
    const lineCountForTurn = turnLineCount(turn, lineCount);
    let line = (k * 211 + 7) % lineCountForTurn;
    if (k % 7 === 0) line = lineCountForTurn + 50; // exercise clamping
    if (k % 5 === 0) line = 0;
    positions.push({ turn, line });
  }
  positions.push({ turn: turnCount - 1, line: 999999 });
  return positions;
}

function snapshotCaches(cacheStats) {
  if (cacheStats === null) return null;
  const caches = {};
  for (const [name, stats] of Object.entries(cacheStats.caches)) {
    caches[name] = {
      bytes: stats.bytes,
      peakBytes: stats.peakBytes,
      maxBytes: stats.maxBytes,
      entries: stats.entries,
      hits: stats.hits,
      misses: stats.misses,
      evictions: stats.evictions,
      oversized: stats.oversized,
    };
  }
  return {
    totalBytes: cacheStats.totalBytes,
    peakTotalBytes: cacheStats.peakTotalBytes,
    maxCacheBytes: cacheStats.maxCacheBytes,
    caches,
    turnCache: {
      bytes: cacheStats.turnCache.bytes,
      peakBytes: cacheStats.turnCache.peakBytes,
      maxBytes: cacheStats.turnCache.maxBytes,
      entries: cacheStats.turnCache.entries,
      hits: cacheStats.turnCache.hits,
      misses: cacheStats.turnCache.misses,
      evictions: cacheStats.turnCache.evictions,
      oversized: cacheStats.turnCache.oversized,
    },
  };
}

const host = new Host({ rows, cols, tabWidth });
const appendTimesMs = [];
const scrollTimesMs = [];
const sweepTimesMs = [];
const growth = [];
let maxParsedLinesPerScroll = 0;
let maxLayoutLinesPerScroll = 0;
let referenceMismatches = 0;
let fixtureGenerationMs = 0;

function runScrollSamples(positions, turnCount, timeBucket) {
  const viewports = [];
  const referenceViewports = [];
  let bucketTotal = 0;
  for (const position of positions) {
    const parsedBefore = host.work ? host.work.parsedLines : 0;
    const layoutBefore = host.work ? host.work.layoutComputations : 0;
    const before = nowMs();
    const viewport = host.scrollTo(position.turn, position.line);
    const elapsed = nowMs() - before;
    timeBucket.push(elapsed);
    bucketTotal += elapsed;
    if (host.work) {
      const parsedDelta = host.work.parsedLines - parsedBefore;
      const layoutDelta = host.work.layoutComputations - layoutBefore;
      if (parsedDelta > maxParsedLinesPerScroll) maxParsedLinesPerScroll = parsedDelta;
      if (layoutDelta > maxLayoutLinesPerScroll) maxLayoutLinesPerScroll = layoutDelta;
    }
    viewports.push(viewport);
  }
  for (let index = 0; index < positions.length; index += 1) {
    const position = positions[index];
    const reference = referenceViewport({
      turnCount,
      lines,
      rows,
      cols,
      tabWidth,
      turn: position.turn,
      line: position.line,
    });
    referenceViewports.push(reference);
    if (
      JSON.stringify(canonicalViewport(viewports[index])) !==
      JSON.stringify(canonicalViewport(reference))
    ) {
      referenceMismatches += 1;
      throw new Error(
        `reference mismatch at ${JSON.stringify({ hostName, turnCount, position })}`,
      );
    }
  }
  return {
    digest: digestViewports(viewports),
    referenceDigest: digestViewports(referenceViewports),
    totalMs: bucketTotal,
    sampled: positions.length,
  };
}

function takeCheckpoint(turnCount) {
  const positions = samplePositions(turnCount, lines);
  const sampled = runScrollSamples(positions, turnCount, scrollTimesMs);
  if (sampled.digest !== sampled.referenceDigest) {
    throw new Error(`checkpoint reference digest mismatch at turns=${turnCount}`);
  }
  const memory = sampleMemory();
  const cacheStats = host.cacheStats();
  growth.push({
    turns: turnCount,
    last_turn: turnCount - 1,
    correctness_digest: sampled.digest,
    reference_digest: sampled.referenceDigest,
    reference_match: true,
    sampled_scrolls: sampled.sampled,
    scan_ms: round(sampled.totalMs, 3),
    ...memory,
    cache: snapshotCaches(cacheStats),
  });
}

const checkpoints = [0];
for (let count = 100; count <= turns; count += 100) checkpoints.push(count);
if (checkpoints[checkpoints.length - 1] !== turns) checkpoints.push(turns);
const checkpointSet = new Set(checkpoints);

let finalSweep = null;
try {
  if (checkpointSet.has(0)) takeCheckpoint(0);
  for (let turnIndex = 0; turnIndex < turns; turnIndex += 1) {
    const started = nowMs();
    const value = makeTurn(turnIndex, lines);
    fixtureGenerationMs += nowMs() - started;
    const before = nowMs();
    host.appendTurn(value);
    appendTimesMs.push(nowMs() - before);
    const count = turnIndex + 1;
    if (checkpointSet.has(count)) takeCheckpoint(count);
  }
  const sweep = sweepPositions(turns, lines);
  const sweepResult = runScrollSamples(sweep, turns, sweepTimesMs);
  if (sweepResult.digest !== sweepResult.referenceDigest) {
    throw new Error("final sweep reference digest mismatch");
  }
  finalSweep = {
    positions: sweep.length,
    correctness_digest: sweepResult.digest,
    reference_digest: sweepResult.referenceDigest,
    reference_match: true,
    scroll_ms: timingStats(sweepTimesMs),
  };

  const finalMemory = sampleMemory();
  const cacheStats = host.cacheStats();
  const diskStats = host.diskStats();
  const retained = host.retainedStats ? host.retainedStats() : null;
  const work = host.work ? { ...host.work } : null;
  for (const cache of cacheStats
    ? Object.values(cacheStats.caches)
    : []) {
    if (cache.peakBytes > cache.maxBytes || cache.bytes > cache.maxBytes) {
      throw new Error(`cache ${cache.name} exceeded its byte cap`);
    }
  }
  if (
    cacheStats &&
    (cacheStats.peakTotalBytes > cacheStats.maxCacheBytes ||
      cacheStats.totalBytes > cacheStats.maxCacheBytes)
  ) {
    throw new Error("aggregate cache cap exceeded");
  }
  if (referenceMismatches !== 0) {
    throw new Error(`reference mismatches: ${referenceMismatches}`);
  }

  const allScrollTimes = [...scrollTimesMs, ...sweepTimesMs];
  const report = {
    schema: "ozma.claude_bench.acquire.presentation.measurement/1",
    host: hostName,
    runtime,
    runtime_version: runtimeVersion,
    pid: process.pid,
    argv: process.argv.slice(2),
    expose_gc: true,
    workload: {
      turns,
      lines,
      rows,
      cols,
      tabWidth,
      checkpoint_turns: checkpoints,
    },
    append_ms: timingStats(appendTimesMs),
    scroll_ms: timingStats(scrollTimesMs),
    sweep_scroll_ms: timingStats(sweepTimesMs),
    scroll_all_ms: timingStats(allScrollTimes),
    fixture_generation_ms: round(fixtureGenerationMs, 3),
    max_parsed_lines_per_scroll: maxParsedLinesPerScroll,
    max_layout_lines_per_scroll: maxLayoutLinesPerScroll,
    growth,
    final_sweep: finalSweep,
    final: {
      turns: host.turnCount,
      total_lines: host.totalLines,
      memory: finalMemory,
      retained,
      caches: cacheStats
        ? {
            caches: cacheStats.caches,
            turnCache: cacheStats.turnCache,
            totalBytes: cacheStats.totalBytes,
            peakTotalBytes: cacheStats.peakTotalBytes,
            maxCacheBytes: cacheStats.maxCacheBytes,
            readAheadLines: cacheStats.readAheadLines,
            readAheadTurns: cacheStats.readAheadTurns,
          }
        : null,
      work,
      disk: diskStats,
    },
  };
  writeFileSync(outputPath, `${JSON.stringify(report, null, 2)}\n`);
  console.log(
    `${runtime} ${hostName}: turns=${turns} lines=${lines} ` +
      `append_total_ms=${report.append_ms.total_ms} ` +
      `scroll_tail_ms=${report.scroll_ms.median_ms} ` +
      `pss_kib=${finalMemory.pss_kib} heap_mib=${finalMemory.heap_used_mib} ` +
      `parsed_lines=${work ? work.parsedLines : "n/a"} ` +
      `cache_peak=${cacheStats ? cacheStats.peakTotalBytes : "n/a"}`,
  );
} finally {
  host.close();
}
