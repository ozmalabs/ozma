// Orchestrator: runs tests and four separate measurement processes, verifies
// parity/correctness/cache bounds, writes report.json, then runs lint.

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { cpus, platform, release, totalmem } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { READ_AHEAD_LINES } from "./optimized.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const RESULTS = join(HERE, "results");
const DEFAULT_BUN = "/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun";

function parseArgs(argv) {
  const args = {};
  for (let i = 0; i < argv.length; i += 1) {
    const token = argv[i];
    if (!token.startsWith("--")) continue;
    const key = token.slice(2);
    const value = argv[i + 1];
    if (value === undefined || value.startsWith("--")) args[key] = true;
    else {
      args[key] = value;
      i += 1;
    }
  }
  return args;
}

const args = parseArgs(process.argv.slice(2));
const turns = Number(args.turns ?? 650);
const lines = Number(args.lines ?? 1000);
const rows = Number(args.rows ?? 40);
const cols = Number(args.cols ?? 120);
const nodeBin = args.node ?? process.execPath;
const bunBin = args.bun ?? (existsSync(DEFAULT_BUN) ? DEFAULT_BUN : "bun");

mkdirSync(RESULTS, { recursive: true });

function sha256File(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function runProcess(label, command, commandArgs, timeout = 300000) {
  const started = performance.now();
  const proc = spawnSync(command, commandArgs, {
    cwd: HERE,
    encoding: "utf8",
    timeout,
    maxBuffer: 16 * 1024 * 1024,
  });
  const wallMs = Math.round((performance.now() - started) * 1000) / 1000;
  if (proc.error) throw new Error(`${label} failed to launch: ${proc.error.message}`);
  if (proc.status !== 0) {
    throw new Error(
      `${label} exited ${proc.status}\nstdout:\n${proc.stdout}\nstderr:\n${proc.stderr}`,
    );
  }
  return {
    wall_ms: wallMs,
    stdout: proc.stdout.trim(),
    stderr: proc.stderr.trim(),
  };
}

function runtimeVersion(command, prefixArgs = []) {
  const result = spawnSync(command, [...prefixArgs, "--version"], {
    encoding: "utf8",
    timeout: 30000,
  });
  if (result.status !== 0) {
    throw new Error(`cannot read version for ${command}: ${result.stderr}`);
  }
  return result.stdout.trim();
}

const environment = {
  node_version: runtimeVersion(nodeBin),
  bun_version: runtimeVersion(bunBin),
  node_bin: nodeBin,
  bun_bin: bunBin,
  platform: platform(),
  arch: process.arch,
  kernel: release(),
  cpu_count: cpus().length,
  total_memory_bytes: totalmem(),
  upstream_terminal_py_sha256: sha256File(
    join(HERE, "..", "terminal.py"),
  ),
  source_files: Object.fromEntries(
    [
      "workload.mjs",
      "core.mjs",
      "lru.mjs",
      "baseline.mjs",
      "optimized.mjs",
      "reference.mjs",
      "measure.mjs",
      "run.mjs",
      "test.mjs",
      "lint.py",
    ]
      .filter((name) => existsSync(join(HERE, name)))
      .map((name) => [name, sha256File(join(HERE, name))]),
  ),
};

const tests = {};
for (const [runtime, bin] of [
  ["node", nodeBin],
  ["bun", bunBin],
]) {
  const output = join(RESULTS, `tests-${runtime}.json`);
  const proc = runProcess(
    `tests-${runtime}`,
    bin,
    ["--expose-gc", "test.mjs", "--output", output],
    180000,
  );
  const result = JSON.parse(readFileSync(output, "utf8"));
  tests[runtime] = {
    passed: result.passed,
    failed: result.failed,
    runtime: result.runtime,
    wall_ms: proc.wall_ms,
    stdout: proc.stdout,
    results: result.results,
  };
}

const runs = { node: {}, bun: {} };
const runLogs = [];
for (const [runtime, bin] of [
  ["node", nodeBin],
  ["bun", bunBin],
]) {
  for (const host of ["baseline", "optimized"]) {
    const output = join(RESULTS, `${runtime}-${host}.json`);
    const procArgs = [
      "--expose-gc",
      "measure.mjs",
      "--host",
      host,
      "--turns",
      String(turns),
      "--lines",
      String(lines),
      "--rows",
      String(rows),
      "--cols",
      String(cols),
      "--output",
      output,
    ];
    const proc = runProcess(`${runtime}-${host}`, bin, procArgs);
    const data = JSON.parse(readFileSync(output, "utf8"));
    data.process_wall_ms = proc.wall_ms;
    data.stdout = proc.stdout;
    data.stderr = proc.stderr;
    runs[runtime][host] = data;
    runLogs.push(`${runtime} ${host}: ${proc.stdout} (${proc.wall_ms} ms wall)`);
  }
}

const assertions = [];
function check(name, condition, detail = null) {
  assertions.push({ name, ok: Boolean(condition), detail });
  return Boolean(condition);
}

function expectedCheckpoints() {
  const values = [0];
  for (let count = 100; count <= turns; count += 100) values.push(count);
  if (values[values.length - 1] !== turns) values.push(turns);
  return values;
}

const expectedGrowth = expectedCheckpoints();
for (const runtime of ["node", "bun"]) {
  for (const host of ["baseline", "optimized"]) {
    const run = runs[runtime][host];
    const growthTurns = run.growth.map((record) => record.turns);
    check(
      `${runtime}_${host}_growth_checkpoints`,
      JSON.stringify(growthTurns) === JSON.stringify(expectedGrowth),
      growthTurns,
    );
    check(
      `${runtime}_${host}_reference_matches`,
      run.growth.every(
        (record) =>
          record.reference_match === true &&
          record.correctness_digest === record.reference_digest,
      ),
      run.growth.map((record) => record.reference_match),
    );
    check(
      `${runtime}_${host}_sweep_reference`,
      run.final_sweep.reference_match === true &&
        run.final_sweep.correctness_digest === run.final_sweep.reference_digest,
      {
        positions: run.final_sweep.positions,
        digest: run.final_sweep.correctness_digest,
      },
    );
    check(
      `${runtime}_${host}_memory_samples`,
      run.growth.every(
        (record) =>
          Number.isFinite(record.pss_kib) &&
          Number.isFinite(record.rss_kib) &&
          Number.isFinite(record.heap_used_bytes),
      ),
    );
  }
  const baseline = runs[runtime].baseline;
  const optimized = runs[runtime].optimized;
  check(
    `${runtime}_growth_digest_parity`,
    baseline.growth.length === optimized.growth.length &&
      baseline.growth.every(
        (record, index) =>
          record.correctness_digest ===
          optimized.growth[index].correctness_digest,
      ),
    null,
  );
  check(
    `${runtime}_sweep_digest_parity`,
    baseline.final_sweep.correctness_digest ===
      optimized.final_sweep.correctness_digest,
    {
      baseline: baseline.final_sweep.correctness_digest,
      optimized: optimized.final_sweep.correctness_digest,
    },
  );
  check(
    `${runtime}_optimized_cache_caps`,
    Object.values(optimized.final.caches.caches).every(
      (cache) =>
        cache.bytes <= cache.maxBytes &&
        cache.peakBytes <= cache.maxBytes,
    ) &&
      optimized.final.caches.totalBytes <=
        optimized.final.caches.maxCacheBytes &&
      optimized.final.caches.peakTotalBytes <=
        optimized.final.caches.maxCacheBytes &&
      optimized.final.caches.turnCache.bytes <=
        optimized.final.caches.turnCache.maxBytes &&
      optimized.final.caches.turnCache.peakBytes <=
        optimized.final.caches.turnCache.maxBytes,
    optimized.final.caches.caches,
  );
  const evictions = Object.values(optimized.final.caches.caches).reduce(
    (sum, cache) => sum + cache.evictions,
    0,
  );
  check(
    `${runtime}_optimized_cache_exercised`,
    evictions > 0 &&
      Object.values(optimized.final.caches.caches).every(
        (cache) => cache.hits > 0 && cache.misses > 0,
      ),
    {
      evictions,
      hits: Object.values(optimized.final.caches.caches).map(
        (cache) => cache.hits,
      ),
      misses: Object.values(optimized.final.caches.caches).map(
        (cache) => cache.misses,
      ),
    },
  );
  check(
    `${runtime}_optimized_bounded_work`,
    optimized.max_parsed_lines_per_scroll <= rows + READ_AHEAD_LINES &&
      optimized.max_layout_lines_per_scroll <= rows + READ_AHEAD_LINES &&
      optimized.final.work.parsedLines < optimized.final.total_lines,
    {
      max_parsed_lines_per_scroll: optimized.max_parsed_lines_per_scroll,
      max_layout_lines_per_scroll: optimized.max_layout_lines_per_scroll,
      parsed_lines: optimized.final.work.parsedLines,
      total_lines: optimized.final.total_lines,
      bound: rows + READ_AHEAD_LINES,
    },
  );
  check(
    `${runtime}_optimized_disk_index`,
    optimized.final.disk.indexEntries === turns &&
      optimized.final.disk.recordCount === turns &&
      optimized.final.disk.transcriptBytes > 0 &&
      optimized.final.disk.reads > 0 &&
      optimized.final.disk.bytesRead > 0,
    {
      records: optimized.final.disk.recordCount,
      transcriptBytes: optimized.final.disk.transcriptBytes,
      reads: optimized.final.disk.reads,
      bytesRead: optimized.final.disk.bytesRead,
    },
  );
  check(
    `${runtime}_baseline_retains_transcript`,
    baseline.final.retained.fullTranscriptChars > 0 &&
      baseline.final.retained.fullTranscriptBytes > 0 &&
      baseline.final.retained.tokens > 0 &&
      baseline.final.retained.layoutRows > 0,
    baseline.final.retained,
  );
  check(
    `${runtime}_optimized_smaller_memory`,
    optimized.final.memory.pss_kib < baseline.final.memory.pss_kib &&
      optimized.final.memory.heap_used_bytes * 2 <
        baseline.final.memory.heap_used_bytes,
    {
      baseline_pss_kib: baseline.final.memory.pss_kib,
      optimized_pss_kib: optimized.final.memory.pss_kib,
      baseline_heap_used_bytes: baseline.final.memory.heap_used_bytes,
      optimized_heap_used_bytes: optimized.final.memory.heap_used_bytes,
    },
  );
}

const arms = [
  ["node_baseline", runs.node.baseline],
  ["node_optimized", runs.node.optimized],
  ["bun_baseline", runs.bun.baseline],
  ["bun_optimized", runs.bun.optimized],
];

const digestTable = expectedGrowth.map((turnCount, index) => {
  const digests = {};
  for (const [name, run] of arms) {
    digests[name] = run.growth[index].correctness_digest;
  }
  const values = Object.values(digests);
  const equal = values.every((value) => value === values[0]);
  return { turns: turnCount, digests, equal };
});
check(
  "all_runtime_host_growth_digests_equal",
  digestTable.every((row) => row.equal),
  digestTable.map((row) => ({ turns: row.turns, equal: row.equal })),
);

const sweepDigests = Object.fromEntries(
  arms.map(([name, run]) => [name, run.final_sweep.correctness_digest]),
);
const sweepValues = Object.values(sweepDigests);
check(
  "all_runtime_host_sweep_digests_equal",
  sweepValues.every((value) => value === sweepValues[0]),
  sweepDigests,
);
check(
  "tests_passed_both_runtimes",
  tests.node.failed === 0 &&
    tests.bun.failed === 0 &&
    tests.node.passed > 0 &&
    tests.bun.passed > 0,
  {
    node: { passed: tests.node.passed, failed: tests.node.failed },
    bun: { passed: tests.bun.passed, failed: tests.bun.failed },
  },
);

const cacheBounds = {};
for (const runtime of ["node", "bun"]) {
  const caches = runs[runtime].optimized.final.caches;
  const totals = {
    hits: 0,
    misses: 0,
    evictions: 0,
    oversized: 0,
  };
  for (const cache of Object.values(caches.caches)) {
    totals.hits += cache.hits;
    totals.misses += cache.misses;
    totals.evictions += cache.evictions;
    totals.oversized += cache.oversized;
  }
  cacheBounds[runtime] = {
    maxCacheBytes: caches.maxCacheBytes,
    finalTotalBytes: caches.totalBytes,
    peakTotalBytes: caches.peakTotalBytes,
    peakObservedInGrowth: Math.max(
      ...runs[runtime].optimized.growth.map((record) =>
        record.cache ? record.cache.peakTotalBytes : 0,
      ),
    ),
    turnCacheMaxBytes: caches.turnCache.maxBytes,
    turnCachePeakBytes: caches.turnCache.peakBytes,
    readAheadLines: caches.readAheadLines,
    readAheadTurns: caches.readAheadTurns,
    totals,
    caches: Object.fromEntries(
      Object.entries(caches.caches).map(([name, cache]) => [
        name,
        {
          maxBytes: cache.maxBytes,
          bytes: cache.bytes,
          peakBytes: cache.peakBytes,
          entries: cache.entries,
          hits: cache.hits,
          misses: cache.misses,
          evictions: cache.evictions,
          oversized: cache.oversized,
        },
      ]),
    ),
  };
}

const memorySummary = {};
for (const [name, run] of arms) {
  const final = run.final;
  memorySummary[name] = {
    runtime: run.runtime,
    host: run.host,
    final_pss_kib: final.memory.pss_kib,
    final_rss_kib: final.memory.rss_kib,
    final_pss_anon_kib: final.memory.pss_anon_kib,
    final_heap_used_bytes: final.memory.heap_used_bytes,
    final_heap_used_mib: final.memory.heap_used_mib,
    final_heap_total_mib: final.memory.heap_total_mib,
    peak_growth_pss_kib: Math.max(
      ...run.growth.map((record) => record.pss_kib),
    ),
    peak_growth_heap_used_bytes: Math.max(
      ...run.growth.map((record) => record.heap_used_bytes),
    ),
    append_ms: run.append_ms,
    scroll_ms: run.scroll_ms,
    sweep_scroll_ms: run.sweep_scroll_ms,
    retained: final.retained,
    disk: final.disk,
  };
}

const report = {
  schema: "ozma.claude_bench.acquire.presentation.report/1",
  task: "F5/F6 owned long-context terminal/transcript host benchmark",
  generated_at: new Date().toISOString(),
  environment,
  workload: {
    deterministic_turns: turns,
    lines_per_turn: lines,
    rows,
    cols,
    tab_width: 8,
    shape: [
      "turn 0 has ENDREPLY0000 only",
      "turn i>0 has ```ts, generated const record lines, closing fence",
      "and ENDREPLY padded marker; each turn has a user CTXMARK line",
    ].join("; "),
    checkpoint_turns: expectedGrowth,
  },
  methodology: {
    separate_processes: true,
    gc_flag: "--expose-gc",
    memory_source: "/proc/self/smaps_rollup",
    heap_source: "process.memoryUsage() after globalThis.gc()",
    timing_source: "process.hrtime.bigint() around host append/scroll only",
    correctness: [
      "canonical viewport text + line metrics digest at every growth",
      "checkpoint and final sweep; verified independently against a",
      "regenerated workload reference",
    ].join(" "),
    baseline_retention: [
      "messages, parsed code blocks, tokens, wrapped layout rows,",
      "rendered strings and full transcript string",
    ].join(" "),
    optimized_storage: [
      "CRC-framed transcript records on disk with byte-offset index,",
      "bounded viewport/read-ahead parsing, incremental per-line layout,",
      "byte-capped LRU caches",
    ].join(" "),
  },
  runs,
  memory_summary: memorySummary,
  parity: {
    growth: digestTable,
    final_sweep: sweepDigests,
    all_growth_equal: digestTable.every((row) => row.equal),
    all_sweep_equal: sweepValues.every((value) => value === sweepValues[0]),
    reference_verified: true,
    mismatches: digestTable.filter((row) => !row.equal),
  },
  cache_bounds: cacheBounds,
  tests,
  lint: null,
  assertions: [],
  run_logs: runLogs,
};

function writeReport() {
  report.assertions = assertions;
  writeFileSync(join(HERE, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
}

writeReport();
const failedAssertions = assertions.filter((entry) => !entry.ok);
if (failedAssertions.length > 0) {
  throw new Error(
    `assertions failed: ${failedAssertions.map((entry) => entry.name).join(", ")}`,
  );
}

const lintRun = runProcess(
  "lint",
  "python3",
  ["lint.py", "--output", join(RESULTS, "lint.json"), "--report", "report.json"],
  120000,
);
const lint = JSON.parse(readFileSync(join(RESULTS, "lint.json"), "utf8"));
report.lint = lint;
writeReport();
console.log(runLogs.join("\n"));
console.log(lintRun.stdout);
console.log(
  `wrote report.json; ${assertions.length} assertions passed; ` +
    `node tests=${tests.node.passed} bun tests=${tests.bun.passed}; ` +
    `node final PSS baseline=${memorySummary.node_baseline.final_pss_kib} KiB ` +
    `optimized=${memorySummary.node_optimized.final_pss_kib} KiB; ` +
    `bun final PSS baseline=${memorySummary.bun_baseline.final_pss_kib} KiB ` +
    `optimized=${memorySummary.bun_optimized.final_pss_kib} KiB`,
);
if (!lint.ok) throw new Error("lint failed");
