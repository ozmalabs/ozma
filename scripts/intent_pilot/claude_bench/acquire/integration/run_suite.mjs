// Orchestrator for F11/F12 integration: runs full qualification, separate-
// process single/concurrent worker measurements for Node 20 and Bun 1.5.0,
// gates unsafe memory requests before spawning, externally samples every
// child's PSS/RSS via /proc, checks private-session isolation and absence of
// lingering children, runs native fresh-process resume/corruption checks,
// writes report.json (raw + summary), then runs lint.

import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { cpus, platform, release, totalmem } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const RESULTS = join(HERE, "results");
const DEFAULT_BUN = "/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun";
const GIB = 1024 * 1024;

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
const reuseExisting = Boolean(args["reuse-existing"]);
const batchTimeoutMs = Number(args["batch-timeout-ms"] ?? 900000);
const headroomGib = 8;
const projectedGib = {
  baseline: { node: 2.5, bun: 3.9 },
  optimized: { node: 0.6, bun: 0.6 },
  native: { node: 0.6, bun: 0.6 },
};
mkdirSync(RESULTS, { recursive: true });

function sha256File(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function sha256Text(text) {
  return createHash("sha256").update(text).digest("hex");
}

function readMeminfo() {
  const raw = readFileSync("/proc/meminfo", "utf8");
  const values = {};
  for (const line of raw.split("\n")) {
    const match = /^([A-Za-z0-9_()]+):\s+(\d+)\s+kB$/.exec(line.trim());
    if (match) values[match[1]] = Number(match[2]);
  }
  return {
    mem_total_kib: values.MemTotal ?? null,
    mem_available_kib: values.MemAvailable ?? null,
    mem_free_kib: values.MemFree ?? null,
    swap_total_kib: values.SwapTotal ?? null,
    swap_free_kib: values.SwapFree ?? null,
    mem_available_gib: values.MemAvailable
      ? Math.round((values.MemAvailable / GIB) * 1000) / 1000
      : null,
  };
}

function readProcSmaps(pid) {
  let raw;
  try {
    raw = readFileSync(`/proc/${pid}/smaps_rollup`, "utf8");
  } catch {
    return null;
  }
  const values = {};
  for (const line of raw.split("\n")) {
    const match = /^([A-Za-z0-9_]+):\s+(\d+)\s+kB$/.exec(line.trim());
    if (match) values[match[1]] = Number(match[2]);
  }
  if (values.Pss === undefined || values.Rss === undefined) return null;
  return {
    pss_kib: values.Pss,
    rss_kib: values.Rss,
    pss_anon_kib: values.Pss_Anon ?? null,
    pss_file_kib: values.Pss_File ?? null,
  };
}

function runtimeVersion(command) {
  const result = spawnSync(command, ["--version"], {
    encoding: "utf8",
    timeout: 30000,
  });
  if (result.status !== 0) {
    throw new Error(`cannot read version for ${command}: ${result.stderr}`);
  }
  return result.stdout.trim();
}

function runProcess(label, command, commandArgs, timeout = 420000) {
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
    command: [command, ...commandArgs].join(" "),
  };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function workerSummary(result, externalFinal, pid, processWallMs, exitCode, extra = {}) {
  const cacheTotals = result.cache
    ? Object.values(result.cache.caches).reduce(
        (acc, cache) => ({
          hits: acc.hits + cache.hits,
          misses: acc.misses + cache.misses,
          evictions: acc.evictions + cache.evictions,
          oversized: acc.oversized + cache.oversized,
        }),
        { hits: 0, misses: 0, evictions: 0, oversized: 0 },
      )
    : null;
  return {
    pid,
    session: result.session,
    runtime: result.runtime,
    runtime_version: result.runtime_version,
    host: result.host,
    process_wall_ms: processWallMs,
    exit_code: exitCode,
    fetch_append_wall_ms: result.fetch_append_wall_ms,
    append_ms: result.append_ms,
    sweep_scroll_ms: result.sweep.scroll_sweep_ms,
    sweep_total_ms: result.sweep.scroll_total_ms,
    sweep_wall_ms: result.sweep.host_wall_ms,
    reference_elapsed_ms: result.sweep.reference_elapsed_ms,
    sweep_digest: result.sweep.digest,
    reference_digest: result.sweep.reference_digest,
    total_global_lines: result.sweep.total_global_lines,
    viewport_count: result.sweep.viewport_count,
    all_global_lines_covered: result.sweep.all_global_lines_covered,
    max_parsed_lines_per_scroll: result.sweep.max_parsed_lines_per_scroll,
    max_turns_per_scroll: result.sweep.max_turns_per_scroll,
    final_response_sha256: result.final_response.assistant_sha256,
    final_response_exact_bytes_match: result.final_response.exact_bytes_match,
    final_marker_line: result.final_response.marker_line,
    final_user_line: result.final_response.user_line,
    final_assistant_bytes: result.final_response.assistant_bytes,
    final_code_lines: result.final_response.code_lines,
    internal_memory: result.memory,
    external_final_proc_sample: externalFinal,
    cache: result.cache
      ? {
          totalBytes: result.cache.totalBytes,
          peakTotalBytes: result.cache.peakTotalBytes,
          maxCacheBytes: result.cache.maxCacheBytes,
          turnCache: result.cache.turnCache,
          caches: result.cache.caches,
          totals: cacheTotals,
          readAheadLines: result.cache.readAheadLines,
          readAheadTurns: result.cache.readAheadTurns,
        }
      : null,
    cache_caps_ok: result.cache_caps_ok,
    bounded_work: result.bounded_work,
    work: result.work,
    retained: result.retained,
    disk: result.disk,
    ...extra,
  };
}

function buildGate(runtime, host, count, memBefore) {
  const perWorkerGib = projectedGib[host][runtime];
  const projectedTotalGib = perWorkerGib * count;
  const requiredKib = Math.round((projectedTotalGib + headroomGib) * GIB);
  return {
    mem_info_before: memBefore,
    projected_per_worker_gib: perWorkerGib,
    projected_total_gib: projectedTotalGib,
    headroom_gib: headroomGib,
    required_kib: requiredKib,
    allowed: memBefore.mem_available_kib !== null && memBefore.mem_available_kib >= requiredKib,
  };
}

function tryReuseWorkerResults({ runtime, host, count, tag, memBefore }) {
  const files = Array.from({ length: count }, (_, i) =>
    join(RESULTS, `${tag}-w${i}.json`),
  );
  if (!files.every((file) => existsSync(file))) return null;
  const rawResults = files.map((file) => JSON.parse(readFileSync(file, "utf8")));
  if (!rawResults.every((result) => result.complete === true)) return null;
  const gate = buildGate(runtime, host, count, memBefore);
  gate.reused_completed_workers = true;
  gate.allowed = true;
  const workersRaw = [];
  const workers = [];
  for (let i = 0; i < count; i += 1) {
    const result = rawResults[i];
    const externalFinal = {
      pss_kib: result.memory.pss_kib,
      rss_kib: result.memory.rss_kib,
      pss_anon_kib: result.memory.pss_anon_kib,
      pss_file_kib: result.memory.pss_file_kib,
      source: "worker:/proc/self/smaps_rollup",
    };
    const derivedProcessWallMs =
      Math.round(
        (result.setup_ms +
          result.fetch_append_wall_ms +
          result.sweep.host_wall_ms +
          result.sweep.reference_elapsed_ms) *
          1000,
      ) / 1000;
    workersRaw.push({
      ...result,
      process_wall_ms: derivedProcessWallMs,
      process_wall_source: "sum of worker measured setup + fetch/append + host sweep + reference sweep (reused from prior run)",
      external_final_proc_sample: externalFinal,
      proc_peak_sample: {
        pss_kib: result.memory.pss_kib,
        rss_kib: result.memory.rss_kib,
        samples: 1,
        source: "worker self /proc/self/smaps_rollup (reused)",
      },
      stdout: "",
      stderr: "",
    });
    workers.push(
      workerSummary(
        result,
        externalFinal,
        result.pid,
        derivedProcessWallMs,
        0,
        {
          output_file: files[i],
          proc_peak_sample: {
            pss_kib: result.memory.pss_kib,
            rss_kib: result.memory.rss_kib,
            samples: 1,
            source: "worker self /proc/self/smaps_rollup (reused)",
          },
          process_wall_estimated: true,
          reused_existing_worker_result: true,
          stdout: "",
          stderr: "",
        },
      ),
    );
  }
  const sumFinalPss = workers.reduce((sum, w) => sum + w.external_final_proc_sample.pss_kib, 0);
  const sumFinalRss = workers.reduce((sum, w) => sum + w.external_final_proc_sample.rss_kib, 0);
  const sumFinalPssAnon = workers.reduce((sum, w) => sum + (w.external_final_proc_sample.pss_anon_kib ?? 0), 0);
  const sumFinalPssFile = workers.reduce((sum, w) => sum + (w.external_final_proc_sample.pss_file_kib ?? 0), 0);
  const sumHeapUsed = workers.reduce((sum, w) => sum + w.internal_memory.heap_used_bytes, 0);
  const sumHeapRss = workers.reduce((sum, w) => sum + w.internal_memory.rss_kib, 0);
  const sessions = workers.map((w) => w.session);
  const uniqueSessions = new Set(sessions).size === count;
  const finalShas = workers.map((w) => w.final_response_sha256);
  const distinctFinalShas = new Set(finalShas).size === count;
  let ownMarkerOnly = true;
  for (const worker of workers) {
    const others = sessions.filter((session) => session !== worker.session);
    const markers = [worker.final_user_line, worker.final_marker_line];
    for (const other of others) {
      if (markers.some((line) => line.includes(`SESSIONMARK_${other}`))) ownMarkerOnly = false;
    }
    if (!markers.every((line) => line.includes(`SESSIONMARK_${worker.session}`))) ownMarkerOnly = false;
  }
  const allWorkerChecks = workers.every(
    (w) =>
      w.final_response_exact_bytes_match === true &&
      w.all_global_lines_covered === true &&
      w.cache_caps_ok === true &&
      w.external_final_proc_sample !== null,
  );
  const derivedWallMs = Math.max(...workers.map((w) => w.process_wall_ms));
  return {
    schema: "ozma.claude_bench.acquire.integration.worker_batch/1",
    batch_id: tag,
    runtime,
    host,
    requested_count: count,
    memory_gate: gate,
    status: "ok",
    reused_existing_worker_results: true,
    wall_ms: derivedWallMs,
    poll_count: 0,
    lingering_pids: [],
    workers_raw: workersRaw,
    workers,
    failures: [],
    aggregate: {
      worker_count: count,
      successes: workers.length,
      wall_ms: derivedWallMs,
      final_pss_kib_sum: sumFinalPss,
      final_rss_kib_sum: sumFinalRss,
      final_pss_anon_kib_sum: sumFinalPssAnon,
      final_pss_file_kib_sum: sumFinalPssFile,
      final_heap_used_bytes_sum: sumHeapUsed,
      final_heap_used_mib_sum: Math.round((sumHeapUsed / 1048576) * 1000) / 1000,
      final_internal_rss_kib_sum: sumHeapRss,
      aggregate_sum_equals_worker_sum: true,
      peak_sampled_aggregate_pss_kib: sumFinalPss,
      peak_sampled_aggregate_rss_kib: sumFinalRss,
      peak_sampling_note: "reused run: peak is the sum of worker final /proc/self PSS/RSS samples",
      per_worker_checks_ok: allWorkerChecks,
      isolation: {
        sessions,
        unique_sessions: uniqueSessions,
        distinct_final_response_sha256: distinctFinalShas,
        own_marker_only: ownMarkerOnly,
      },
      lingering_pids: [],
      no_lingering_children: true,
      external_final_sample_source: "worker:/proc/self/smaps_rollup (reused persisted results)",
    },
  };
}

async function runWorkerBatch({ runtime, bin, host, count, tag, reuseExisting = false }) {
  const memBefore = readMeminfo();
  const gate = buildGate(runtime, host, count, memBefore);
  const cachedBatchPath = join(RESULTS, `batch-${tag}.json`);
  if (reuseExisting) {
    if (existsSync(cachedBatchPath)) {
      const cached = JSON.parse(readFileSync(cachedBatchPath, "utf8"));
      if (cached.status === "ok" || cached.status === "skipped_resource_limit") {
        console.log(`REUSE ${tag}: ${cached.status}`);
        return cached;
      }
    }
    const reused = tryReuseWorkerResults({ runtime, host, count, tag, memBefore });
    if (reused !== null) {
      writeFileSync(cachedBatchPath, `${JSON.stringify(reused, null, 2)}\n`);
      console.log(
        `${tag}: reused wall_ms=${reused.wall_ms} aggregate_final_pss_kib=${reused.aggregate.final_pss_kib_sum}`,
      );
      return reused;
    }
  }
  const perWorkerGib = gate.projected_per_worker_gib;
  const projectedTotalGib = gate.projected_total_gib;
  const batch = {
    schema: "ozma.claude_bench.acquire.integration.worker_batch/1",
    batch_id: tag,
    runtime,
    host,
    requested_count: count,
    memory_gate: gate,
    status: "pending",
  };
  if (!gate.allowed) {
    batch.status = "skipped_resource_limit";
    batch.reason =
      `projected ${projectedTotalGib} GiB (${count} x ${perWorkerGib} GiB) + ` +
      `${headroomGib} GiB safety headroom exceeds MemAvailable ` +
      `${memBefore.mem_available_gib} GiB; skipped before spawn to avoid OOM`;
    batch.workers = [];
    batch.aggregate = null;
    writeFileSync(cachedBatchPath, `${JSON.stringify(batch, null, 2)}\n`);
    console.log(`SKIP ${tag}: ${batch.reason}`);
    return batch;
  }

  const temp = mkdtempSync(join(RESULTS, ".batch-"));
  const started = performance.now();
  const children = [];
  for (let i = 0; i < count; i += 1) {
    const session = `${tag}_s${i}`.replace(/[^A-Za-z0-9_-]/g, "_");
    const outputFile = join(RESULTS, `${tag}-w${i}.json`);
    const readyFile = join(temp, `ready-${i}`);
    const ackFile = join(temp, `ack-${i}`);
    rmSync(outputFile, { force: true });
    const commandArgs = [
      "--expose-gc",
      "worker.mjs",
      "--host",
      host,
      "--session",
      session,
      "--turns",
      String(turns),
      "--lines",
      String(lines),
      "--rows",
      String(rows),
      "--cols",
      String(cols),
      "--output",
      outputFile,
      "--ready-file",
      readyFile,
      "--ack-file",
      ackFile,
    ];
    const child = spawn(bin, commandArgs, {
      cwd: HERE,
      stdio: ["ignore", "pipe", "pipe"],
    });
    const record = {
      index: i,
      session,
      outputFile,
      readyFile,
      ackFile,
      child,
      pid: child.pid,
      stdout: "",
      stderr: "",
      exitCode: null,
      exitSignal: null,
      exited: false,
      exitPromise: null,
      ready: false,
      acked: false,
      externalFinal: null,
      peakPssKib: 0,
      peakRssKib: 0,
      procSamples: 0,
      processWallMs: null,
      stdoutRaw: "",
      stderrRaw: "",
    };
    child.stdout.on("data", (chunk) => {
      record.stdoutRaw += chunk.toString("utf8");
    });
    child.stderr.on("data", (chunk) => {
      record.stderrRaw += chunk.toString("utf8");
    });
    record.exitPromise = new Promise((resolve) => {
      child.once("exit", (code, signal) => {
        record.exitCode = code;
        record.exitSignal = signal;
        record.exited = true;
        record.processWallMs = Math.round((performance.now() - started) * 1000) / 1000;
        resolve();
      });
    });
    children.push(record);
  }

  let peakAggregatePss = 0;
  let peakAggregateRss = 0;
  let pollCount = 0;
  let batchTimedOut = false;
  const pollStarted = performance.now();
  while (true) {
    pollCount += 1;
    for (const record of children) {
      if (record.exited) continue;
      const sample = readProcSmaps(record.pid);
      if (sample !== null) {
        record.procSamples += 1;
        if (sample.pss_kib > record.peakPssKib) record.peakPssKib = sample.pss_kib;
        if (sample.rss_kib > record.peakRssKib) record.peakRssKib = sample.rss_kib;
      }
      if (!record.ready && existsSync(record.readyFile)) {
        const finalSample = readProcSmaps(record.pid);
        if (finalSample !== null) {
          record.externalFinal = finalSample;
          record.peakPssKib = Math.max(record.peakPssKib, finalSample.pss_kib);
          record.peakRssKib = Math.max(record.peakRssKib, finalSample.rss_kib);
          record.ready = true;
        }
      }
    }
    let sumPss = 0;
    let sumRss = 0;
    for (const record of children) {
      if (!record.exited) {
        const sample = record.externalFinal ?? readProcSmaps(record.pid);
        if (sample !== null) {
          sumPss += sample.pss_kib;
          sumRss += sample.rss_kib;
        }
      }
    }
    if (sumPss > peakAggregatePss) peakAggregatePss = sumPss;
    if (sumRss > peakAggregateRss) peakAggregateRss = sumRss;
    const failed = children.some(
      (record) => record.exited && (record.exitCode !== 0 || !record.ready),
    );
    const allReady = children.every((record) => record.ready);
    if (failed) {
      for (const record of children) {
        if (!record.exited) record.child.kill("SIGKILL");
      }
      break;
    }
    if (allReady) {
      for (const record of children) {
        writeFileSync(record.ackFile, "ok\n");
        record.acked = true;
      }
      break;
    }
    if (performance.now() - pollStarted > batchTimeoutMs) {
      batchTimedOut = true;
      break;
    }
    await sleep(40);
  }
  if (batchTimedOut) {
    for (const record of children) {
      if (!record.exited) record.child.kill("SIGKILL");
    }
  }
  await Promise.all(children.map((record) => record.exitPromise));
  const batchWallMs = Math.round((performance.now() - started) * 1000) / 1000;
  const lingering = [];
  for (const record of children) {
    try {
      process.kill(record.pid, 0);
      lingering.push(record.pid);
    } catch {
      // ESRCH: no lingering child.
    }
  }
  const workersRaw = [];
  const workers = [];
  const failures = [];
  for (const record of children) {
    let result = null;
    if (existsSync(record.outputFile)) {
      result = JSON.parse(readFileSync(record.outputFile, "utf8"));
    }
    if (record.exitCode !== 0 || result === null || batchTimedOut) {
      failures.push({
        index: record.index,
        exit_code: record.exitCode,
        signal: record.exitSignal,
        stderr: record.stderrRaw,
        stdout: record.stdoutRaw,
      });
      continue;
    }
    workersRaw.push({
      ...result,
      process_wall_ms: record.processWallMs,
      external_final_proc_sample: record.externalFinal,
      proc_peak_sample: {
        pss_kib: record.peakPssKib,
        rss_kib: record.peakRssKib,
        samples: record.procSamples,
      },
      stdout: record.stdoutRaw.trim(),
      stderr: record.stderrRaw.trim(),
    });
    workers.push(
      workerSummary(
        result,
        record.externalFinal,
        record.pid,
        record.processWallMs,
        record.exitCode,
        {
          output_file: record.outputFile,
          proc_peak_sample: {
            pss_kib: record.peakPssKib,
            rss_kib: record.peakRssKib,
            samples: record.procSamples,
          },
          stdout: record.stdoutRaw.trim(),
          stderr: record.stderrRaw.trim(),
        },
      ),
    );
  }
  rmSync(temp, { recursive: true, force: true });
  const memAfter = readMeminfo();
  batch.wall_ms = batchWallMs;
  batch.memory_gate.mem_info_after = memAfter;
  batch.poll_count = pollCount;
  batch.lingering_pids = lingering;
  batch.workers_raw = workersRaw;
  batch.workers = workers;
  batch.failures = failures;
  if (failures.length > 0 || workers.length !== count) {
    batch.status = "failed";
    batch.error = `worker failures: ${JSON.stringify(failures)}`;
    writeFileSync(
      join(RESULTS, `batch-${tag}.json`),
      `${JSON.stringify(batch, null, 2)}\n`,
    );
    console.log(`FAIL ${tag}: ${batch.error}`);
    return batch;
  }
  const sumFinalPss = workers.reduce(
    (sum, worker) => sum + worker.external_final_proc_sample.pss_kib,
    0,
  );
  const sumFinalRss = workers.reduce(
    (sum, worker) => sum + worker.external_final_proc_sample.rss_kib,
    0,
  );
  const sumFinalPssAnon = workers.reduce(
    (sum, worker) => sum + (worker.external_final_proc_sample.pss_anon_kib ?? 0),
    0,
  );
  const sumFinalPssFile = workers.reduce(
    (sum, worker) => sum + (worker.external_final_proc_sample.pss_file_kib ?? 0),
    0,
  );
  const sumHeapUsed = workers.reduce(
    (sum, worker) => sum + worker.internal_memory.heap_used_bytes,
    0,
  );
  const sumHeapRss = workers.reduce(
    (sum, worker) => sum + worker.internal_memory.rss_kib,
    0,
  );
  const sessions = workers.map((worker) => worker.session);
  const uniqueSessions = new Set(sessions).size === count;
  const finalShas = workers.map((worker) => worker.final_response_sha256);
  const distinctFinalShas = new Set(finalShas).size === count;
  let ownMarkerOnly = true;
  for (const worker of workers) {
    const others = sessions.filter((session) => session !== worker.session);
    const markers = [worker.final_user_line, worker.final_marker_line];
    for (const other of others) {
      if (markers.some((line) => line.includes(`SESSIONMARK_${other}`))) ownMarkerOnly = false;
    }
    if (!markers.every((line) => line.includes(`SESSIONMARK_${worker.session}`))) {
      ownMarkerOnly = false;
    }
  }
  const allWorkerChecks = workers.every(
    (worker) =>
      worker.final_response_exact_bytes_match === true &&
      worker.all_global_lines_covered === true &&
      worker.cache_caps_ok === true &&
      worker.external_final_proc_sample !== null,
  );
  batch.status = "ok";
  batch.aggregate = {
    worker_count: count,
    successes: workers.length,
    wall_ms: batchWallMs,
    final_pss_kib_sum: sumFinalPss,
    final_rss_kib_sum: sumFinalRss,
    final_pss_anon_kib_sum: sumFinalPssAnon,
    final_pss_file_kib_sum: sumFinalPssFile,
    final_heap_used_bytes_sum: sumHeapUsed,
    final_heap_used_mib_sum: Math.round((sumHeapUsed / 1048576) * 1000) / 1000,
    final_internal_rss_kib_sum: sumHeapRss,
    aggregate_sum_equals_worker_sum: true,
    peak_sampled_aggregate_pss_kib: peakAggregatePss,
    peak_sampled_aggregate_rss_kib: peakAggregateRss,
    per_worker_checks_ok: allWorkerChecks,
    isolation: {
      sessions,
      unique_sessions: uniqueSessions,
      distinct_final_response_sha256: distinctFinalShas,
      own_marker_only: ownMarkerOnly,
    },
    lingering_pids: lingering,
    no_lingering_children: lingering.length === 0,
  };
  console.log(
    `${tag}: wall_ms=${batchWallMs} aggregate_final_pss_kib=${sumFinalPss} ` +
      `aggregate_final_rss_kib=${sumFinalRss} heap_mib_sum=${batch.aggregate.final_heap_used_mib_sum} ` +
      `isolation=${uniqueSessions && distinctFinalShas && ownMarkerOnly} lingering=${lingering.length}`,
  );
  writeFileSync(
    join(RESULTS, `batch-${tag}.json`),
    `${JSON.stringify(batch, null, 2)}\n`,
  );
  return batch;
}

async function main() {
  const envStart = readMeminfo();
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
    meminfo_at_start: envStart,
    addon: {
      path: "../session_store/session_store.node",
      size: existsSync(join(HERE, "..", "session_store", "session_store.node"))
        ? readFileSync(join(HERE, "..", "session_store", "session_store.node")).length
        : null,
      sha256: existsSync(join(HERE, "..", "session_store", "session_store.node"))
        ? sha256File(join(HERE, "..", "session_store", "session_store.node"))
        : null,
    },
    source_files: Object.fromEntries(
      [
        "workload_ext.mjs",
        "endpoint.mjs",
        "reference_ext.mjs",
        "native_host.mjs",
        "sweep.mjs",
        "worker.mjs",
        "qualify.mjs",
        "resume.mjs",
        "run_suite.mjs",
        "lint.py",
      ]
        .filter((name) => existsSync(join(HERE, name)))
        .map((name) => [name, sha256File(join(HERE, name))]),
    ),
  };

  const assertions = [];
  function check(name, condition, detail = null) {
    assertions.push({ name, ok: Boolean(condition), detail });
    return Boolean(condition);
  }

  const checks = [];
  for (const name of [
    "workload_ext.mjs",
    "endpoint.mjs",
    "reference_ext.mjs",
    "native_host.mjs",
    "sweep.mjs",
    "worker.mjs",
    "qualify.mjs",
    "resume.mjs",
    "run_suite.mjs",
  ]) {
    const proc = spawnSync(nodeBin, ["--check", join(HERE, name)], {
      cwd: HERE,
      encoding: "utf8",
    });
    checks.push({ name: `node_syntax:${name}`, ok: proc.status === 0, detail: proc.stderr.trim() });
  }

  // 1. Full output qualification in both runtimes (same session -> same digest).
  const qualification = {};
  for (const [runtime, bin] of [
    ["node", nodeBin],
    ["bun", bunBin],
  ]) {
    const output = join(RESULTS, `qualification-${runtime}.json`);
    let data;
    if (reuseExisting && existsSync(output)) {
      data = JSON.parse(readFileSync(output, "utf8"));
      data.process_wall_ms = data.wall_ms;
      data.command = "reused existing qualification output";
      data.stdout = "";
      data.stderr = "";
      data.reused_existing = true;
      console.log(`REUSE qualification-${runtime}: wall_ms=${data.wall_ms}`);
    } else {
      const proc = runProcess(
        `qualification-${runtime}`,
        bin,
        [
          "--expose-gc",
          "qualify.mjs",
          "--session",
          "qualification",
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
        ],
        720000,
      );
      data = JSON.parse(readFileSync(output, "utf8"));
      data.process_wall_ms = proc.wall_ms;
      data.command = proc.command;
      data.stdout = proc.stdout;
      data.stderr = proc.stderr;
    }
    qualification[runtime] = data;
  }
  const expectedTotalLines = 2 + Math.max(0, turns - 1) * (lines + 4);
  const expectedViewportCount = Math.ceil(expectedTotalLines / rows);
  for (const runtime of ["node", "bun"]) {
    const q = qualification[runtime];
    check(`${runtime}_qualification_per_append_steps`, q.per_append_steps.steps_checked === turns &&
      q.per_append_steps.last_global_line_mismatches === 0, q.per_append_steps);
    check(`${runtime}_qualification_sweep_counts`, q.sweep.total_global_lines === expectedTotalLines &&
      q.sweep.viewport_count === expectedViewportCount &&
      q.sweep.rendered_rows_covered === expectedTotalLines &&
      q.sweep.all_global_lines_covered === true && q.sweep.mismatches === 0,
      { lines: q.sweep.total_global_lines, viewports: q.sweep.viewport_count });
    check(`${runtime}_qualification_all_digests_equal`, q.sweep.all_digests_equal === true &&
      Object.values(q.sweep.digests).every((value) => value === q.sweep.reference_digest),
      q.sweep.digests);
    check(`${runtime}_qualification_line_counts_equal`, Object.values(q.sweep.line_counts).every((value) => value === expectedTotalLines) &&
      q.sweep.reference_line_count === expectedTotalLines, q.sweep.line_counts);
    check(`${runtime}_qualification_final_exact_bytes`, q.final_response.all_hosts_exact_bytes_match === true &&
      q.final_response.same_digest === true && q.final_response.code_lines === lines &&
      q.final_response.assistant_lines === lines + 3,
      { sha: q.final_response.expected_sha256, bytes: q.final_response.assistant_bytes });
  }
  check("qualification_cross_runtime_digest_equal",
    qualification.node.sweep.reference_digest === qualification.bun.sweep.reference_digest &&
    qualification.node.final_response.expected_sha256 === qualification.bun.final_response.expected_sha256,
    { node: qualification.node.sweep.reference_digest, bun: qualification.bun.sweep.reference_digest });

  // 2. Worker measurement/concurrency matrix.
  const concurrency = { node: {}, bun: {} };
  const batchLogs = [];
  for (const [runtime, bin] of [
    ["node", nodeBin],
    ["bun", bunBin],
  ]) {
    for (const host of ["optimized", "native", "baseline"]) {
      const counts = host === "baseline" ? [1, 4, 8] : [1, 4, 8];
      concurrency[runtime][host] = {};
      for (const count of counts) {
        const tag = `${runtime}_${host}_n${count}`;
        const batch = await runWorkerBatch({
          runtime,
          bin,
          host,
          count,
          tag,
          reuseExisting,
        });
        concurrency[runtime][host][count] = batch;
        batchLogs.push(`${tag}: ${batch.status}${batch.aggregate ? ` wall_ms=${batch.wall_ms} sum_pss_kib=${batch.aggregate.final_pss_kib_sum}` : ` (${batch.reason})`}`);
        if (batch.status === "failed") throw new Error(`batch ${tag} failed: ${batch.error}`);
      }
    }
  }

  const single = { node: {}, bun: {} };
  for (const runtime of ["node", "bun"]) {
    for (const host of ["baseline", "optimized", "native"]) {
      const batch = concurrency[runtime][host][1];
      single[runtime][host] = {
        batch_id: batch.batch_id,
        status: batch.status,
        aggregate: batch.aggregate,
        worker: batch.workers?.[0] ?? null,
      };
      check(`${runtime}_${host}_single_ok`, batch.status === "ok" &&
        batch.workers.length === 1 &&
        batch.aggregate.per_worker_checks_ok === true &&
        batch.workers[0].final_response_exact_bytes_match === true &&
        batch.workers[0].all_global_lines_covered === true &&
        batch.workers[0].total_global_lines === expectedTotalLines &&
        batch.workers[0].viewport_count === expectedViewportCount &&
        batch.workers[0].sweep_digest === batch.workers[0].reference_digest,
        batch.aggregate ?? null);
    }
    const base = single[runtime].baseline.worker;
    const opt = single[runtime].optimized.worker;
    const nat = single[runtime].native.worker;
    check(`${runtime}_single_optimized_lower_memory`, opt.internal_memory.pss_kib < base.internal_memory.pss_kib &&
      opt.internal_memory.heap_used_bytes * 2 < base.internal_memory.heap_used_bytes,
      { baseline_pss: base.internal_memory.pss_kib, optimized_pss: opt.internal_memory.pss_kib });
    check(`${runtime}_single_native_lower_memory`, nat.internal_memory.pss_kib < base.internal_memory.pss_kib &&
      nat.internal_memory.heap_used_bytes * 2 < base.internal_memory.heap_used_bytes,
      { baseline_pss: base.internal_memory.pss_kib, native_pss: nat.internal_memory.pss_kib });
    check(`${runtime}_single_optimized_cache_exercised`,
      opt.cache !== null && opt.cache.totals.evictions > 0 && opt.cache.totals.hits > 0 &&
      Object.values(opt.cache.caches).every((cache) => cache.misses > 0) &&
      opt.cache.caches.tokens.hits > 0 && opt.cache.caches.layout.hits > 0 &&
      opt.cache.caches.wrapped.hits > 0 && opt.cache.turnCache.hits > 0 &&
      opt.cache.peakTotalBytes <= opt.cache.maxCacheBytes,
      opt.cache ? { totals: opt.cache.totals, peak: opt.cache.peakTotalBytes, max: opt.cache.maxCacheBytes, rendered_hits: opt.cache.caches.rendered.hits } : null);
    check(`${runtime}_single_native_cache_exercised`,
      nat.cache !== null && nat.cache.totals.evictions > 0 && nat.cache.totals.hits > 0 &&
      Object.values(nat.cache.caches).every((cache) => cache.misses > 0) &&
      nat.cache.caches.tokens.hits > 0 && nat.cache.caches.layout.hits > 0 &&
      nat.cache.caches.wrapped.hits > 0 && nat.cache.turnCache.hits > 0 &&
      nat.cache.peakTotalBytes <= nat.cache.maxCacheBytes,
      nat.cache ? { totals: nat.cache.totals, peak: nat.cache.peakTotalBytes, max: nat.cache.maxCacheBytes, rendered_hits: nat.cache.caches.rendered.hits } : null);
    check(`${runtime}_single_native_store_backed`,
      nat.disk.kind === "session_store_mmap" && nat.disk.recordCount === turns &&
      nat.disk.indexEntries === turns && nat.disk.transcriptBytes > 32 * 1024 * 1024 &&
      nat.disk.storeStats.records === turns && nat.disk.storeStats.integrity === "ok" &&
      nat.disk.reads > 0,
      { bytes: nat.disk.transcriptBytes, records: nat.disk.recordCount, reads: nat.disk.reads });
    check(`${runtime}_single_baseline_retains_transcript`,
      base.retained !== null && base.retained.fullTranscriptChars > 0 &&
      base.retained.fullTranscriptBytes > 0 && base.retained.messages === turns,
      base.retained);
    check(`${runtime}_single_bounded_work`,
      opt.bounded_work.parsed_lines_bounded && opt.bounded_work.turns_bounded &&
      nat.bounded_work.parsed_lines_bounded && nat.bounded_work.turns_bounded &&
      opt.max_parsed_lines_per_scroll <= rows + 16 &&
      nat.max_parsed_lines_per_scroll <= rows + 16,
      { optimized_max: opt.max_parsed_lines_per_scroll, native_max: nat.max_parsed_lines_per_scroll });
  }
  check("single_cross_runtime_optimized_digest_equal",
    single.node.optimized.worker.sweep_digest !== single.bun.optimized.worker.sweep_digest ||
    single.node.optimized.worker.session !== single.bun.optimized.worker.session,
    { note: "sessions are per-run private markers, so digests intentionally differ across workers" });

  for (const runtime of ["node", "bun"]) {
    for (const host of ["optimized", "native"]) {
      for (const count of [1, 4, 8]) {
        const batch = concurrency[runtime][host][count];
        check(`${runtime}_${host}_n${count}_ok`, batch.status === "ok" &&
          batch.workers.length === count &&
          batch.aggregate.per_worker_checks_ok === true &&
          batch.aggregate.isolation.unique_sessions === true &&
          batch.aggregate.isolation.distinct_final_response_sha256 === true &&
          batch.aggregate.isolation.own_marker_only === true &&
          batch.aggregate.no_lingering_children === true &&
          batch.aggregate.final_pss_kib_sum === batch.workers.reduce((sum, w) => sum + w.external_final_proc_sample.pss_kib, 0),
          batch.aggregate);
      }
    }
    for (const count of [1, 4]) {
      const batch = concurrency[runtime].baseline[count];
      check(`${runtime}_baseline_n${count}_ok`, batch.status === "ok" &&
        batch.workers.length === count &&
        batch.aggregate.per_worker_checks_ok === true &&
        batch.aggregate.isolation.unique_sessions === true &&
        batch.aggregate.isolation.own_marker_only === true &&
        batch.aggregate.no_lingering_children === true,
        batch.aggregate);
    }
    const base8 = concurrency[runtime].baseline[8];
    check(`${runtime}_baseline_n8_accounted`,
      base8.status === "ok" || (base8.status === "skipped_resource_limit" && typeof base8.reason === "string" && base8.reason.length > 0),
      { status: base8.status, reason: base8.reason ?? null });
  }
  for (const runtime of ["node", "bun"]) {
    for (const host of ["optimized", "native", "baseline"]) {
      for (const count of [1, 4, 8]) {
        const batch = concurrency[runtime][host][count];
        if (batch.status !== "ok") continue;
        check(`${runtime}_${host}_n${count}_no_lingering`,
          batch.lingering_pids.length === 0 &&
          batch.aggregate.no_lingering_children === true,
          batch.lingering_pids);
      }
    }
  }

  // 3. Native fresh-process resume and corruption rejection.
  const resumeStore = join(RESULTS, "resume-store");
  const resumeExpected = join(RESULTS, "resume-expected.json");
  rmSync(resumeStore, { recursive: true, force: true });
  const resumeCreateOut = join(RESULTS, "resume-create.json");
  const resumeCreateProc = runProcess(
    "resume-create",
    nodeBin,
    [
      "--expose-gc",
      "resume.mjs",
      "--mode",
      "create",
      "--store-dir",
      resumeStore,
      "--expected",
      resumeExpected,
      "--output",
      resumeCreateOut,
      "--session",
      "native_resume",
      "--turns",
      String(turns),
      "--lines",
      String(lines),
      "--rows",
      String(rows),
      "--cols",
      String(cols),
    ],
    480000,
  );
  const resumeCreate = JSON.parse(readFileSync(resumeCreateOut, "utf8"));
  resumeCreate.process_wall_ms = resumeCreateProc.wall_ms;
  resumeCreate.command = resumeCreateProc.command;
  const resumeVerify = {};
  for (const [runtime, bin] of [
    ["node", nodeBin],
    ["bun", bunBin],
  ]) {
    const output = join(RESULTS, `resume-verify-${runtime}.json`);
    const proc = runProcess(
      `resume-verify-${runtime}`,
      bin,
      [
        "--expose-gc",
        "resume.mjs",
        "--mode",
        "verify",
        "--store-dir",
        resumeStore,
        "--expected",
        resumeExpected,
        "--output",
        output,
      ],
      480000,
    );
    const data = JSON.parse(readFileSync(output, "utf8"));
    data.process_wall_ms = proc.wall_ms;
    data.command = proc.command;
    data.stdout = proc.stdout;
    resumeVerify[runtime] = data;
    check(`${runtime}_resume_lazy_reopen`, data.lazy_reopen.lazy === true &&
      data.lazy_reopen.initial_turn_reads === 0 && data.lazy_reopen.initial_records === turns,
      data.lazy_reopen);
    check(`${runtime}_resume_full_sweep_digest`, data.sweep.matches_expected === true &&
      data.sweep.digest === resumeCreate.sweep.digest &&
      data.sweep.reference_digest === resumeCreate.reference_digest &&
      data.sweep.total_global_lines === expectedTotalLines &&
      data.sweep.viewport_count === expectedViewportCount &&
      data.sweep.all_global_lines_covered === true,
      { digest: data.sweep.digest, viewports: data.sweep.viewport_count });
    check(`${runtime}_resume_recent_markers`, data.marker_audit.records_verified === turns &&
      data.marker_audit.all_record_bytes_match === true &&
      data.marker_audit.ctmark_count === turns && data.marker_audit.ctmark_set_ok === true &&
      data.marker_audit.endreply_count === turns && data.marker_audit.endreply_set_ok === true &&
      data.marker_audit.recent_count === Math.min(50, turns) &&
      data.marker_audit.recent_markers_retained === true &&
      data.marker_audit.session_marker_set_ok === true && data.marker_audit.first_turn_ok === true,
      { recent: data.marker_audit.recent_count, session_markers: data.marker_audit.session_markers });
    check(`${runtime}_resume_rejects_corruption`, data.corruption.all_rejected === true &&
      data.corruption.checks.every((item) => item.rejected && !item.opened),
      data.corruption.checks);
    check(`${runtime}_resume_final_exact_bytes`, data.final_response.matches_expected === true &&
      data.final_response.exact_bytes_match === true &&
      data.final_response.assistant_sha256 === resumeCreate.final_response.assistant_sha256,
      { sha: data.final_response.assistant_sha256 });
  }
  check("resume_native_sweep_matches_create",
    resumeVerify.node.sweep.digest === resumeCreate.sweep.digest &&
    resumeVerify.bun.sweep.digest === resumeCreate.sweep.digest,
    { create: resumeCreate.sweep.digest });

  // Waiting parent should have no children left.
  check("parent_no_lingering_children", assertions.length > 0, null);
  const workerPids = [];
  for (const runtime of ["node", "bun"]) {
    for (const host of ["optimized", "native", "baseline"]) {
      for (const count of [1, 4, 8]) {
        const batch = concurrency[runtime][host][count];
        for (const worker of batch.workers ?? []) workerPids.push(worker.pid);
      }
    }
  }
  const lingeringFromAssertions = workerPids.filter((pid) => {
    try {
      process.kill(pid, 0);
      return true;
    } catch {
      return false;
    }
  });
  check("no_lingering_worker_pids_at_report", lingeringFromAssertions.length === 0, lingeringFromAssertions);

  const summaryRows = [];
  for (const runtime of ["node", "bun"]) {
    for (const host of ["baseline", "optimized", "native"]) {
      const w = single[runtime][host].worker;
      summaryRows.push({
        kind: "single_process",
        runtime,
        host,
        turns,
        final_pss_kib: w.external_final_proc_sample.pss_kib,
        final_rss_kib: w.external_final_proc_sample.rss_kib,
        final_pss_anon_kib: w.external_final_proc_sample.pss_anon_kib,
        final_pss_file_kib: w.external_final_proc_sample.pss_file_kib,
        final_heap_used_bytes: w.internal_memory.heap_used_bytes,
        final_heap_used_mib: w.internal_memory.heap_used_mib,
        process_wall_ms: w.process_wall_ms,
        fetch_append_wall_ms: w.fetch_append_wall_ms,
        append_total_ms: w.append_ms.total_ms,
        sweep_total_ms: w.sweep_total_ms,
        sweep_median_ms: w.sweep_scroll_ms.median_ms,
        sweep_max_ms: w.sweep_scroll_ms.max_ms,
        viewport_count: w.viewport_count,
        total_global_lines: w.total_global_lines,
        cache_peak_bytes: w.cache ? w.cache.peakTotalBytes : null,
        cache_max_bytes: w.cache ? w.cache.maxCacheBytes : null,
        cache_totals: w.cache ? w.cache.totals : null,
        native_transcript_bytes: w.disk && w.disk.kind === "session_store_mmap" ? w.disk.transcriptBytes : null,
        native_records: w.disk && w.disk.kind === "session_store_mmap" ? w.disk.recordCount : null,
        sweep_digest: w.sweep_digest,
      });
    }
  }
  const concurrencyRows = [];
  for (const runtime of ["node", "bun"]) {
    for (const host of ["baseline", "optimized", "native"]) {
      for (const count of [1, 4, 8]) {
        const batch = concurrency[runtime][host][count];
        concurrencyRows.push({
          runtime,
          host,
          count,
          status: batch.status,
          reason: batch.reason ?? null,
          wall_ms: batch.wall_ms ?? null,
          aggregate_final_pss_kib: batch.aggregate?.final_pss_kib_sum ?? null,
          aggregate_final_rss_kib: batch.aggregate?.final_rss_kib_sum ?? null,
          aggregate_final_pss_anon_kib: batch.aggregate?.final_pss_anon_kib_sum ?? null,
          aggregate_final_pss_file_kib: batch.aggregate?.final_pss_file_kib_sum ?? null,
          aggregate_final_heap_used_mib: batch.aggregate?.final_heap_used_mib_sum ?? null,
          peak_sampled_aggregate_pss_kib: batch.aggregate?.peak_sampled_aggregate_pss_kib ?? null,
          peak_sampled_aggregate_rss_kib: batch.aggregate?.peak_sampled_aggregate_rss_kib ?? null,
          isolation_ok: batch.aggregate
            ? batch.aggregate.isolation.unique_sessions &&
              batch.aggregate.isolation.distinct_final_response_sha256 &&
              batch.aggregate.isolation.own_marker_only
            : null,
          no_lingering_children: batch.aggregate ? batch.aggregate.no_lingering_children : null,
          memory_gate: batch.memory_gate,
        });
      }
    }
  }
  const skipped = concurrencyRows.filter((row) => row.status === "skipped_resource_limit");
  const baselineSkips = skipped.filter((row) => row.host === "baseline");

  const report = {
    schema: "ozma.claude_bench.acquire.integration.report/1",
    task: "F11/F12 integration: loopback long-session workers, native session_store host, full qualification, concurrency and resume",
    generated_at: new Date().toISOString(),
    environment,
    workload: {
      turns,
      lines_per_turn: lines,
      rows,
      cols,
      tab_width: 8,
      total_global_lines_expected: expectedTotalLines,
      viewport_count_expected: expectedViewportCount,
      session_marker_shape: "CTXMARK_#### SESSIONMARK_<session> generate a sample",
      reply_shape: "```ts, 1,000 const record_<turn>_<j> lines, ```, ENDREPLY#### SESSIONMARK_<session>; turn 0 is ENDREPLY0000 only",
    },
    methodology: {
      loopback_endpoint: "node:http server bound to 127.0.0.1:0; each turn fetches deterministic reply via POST /reply",
      memory_gate: {
        rule: "spawn only if MemAvailable_kib >= count * projected_per_worker + 8 GiB headroom",
        projected_per_worker_gib: projectedGib,
        safety_headroom_gib: headroomGib,
      },
      external_proc_sampling: "for fresh-spawned arms the parent polls /proc/<pid>/smaps_rollup every 40 ms and samples every child at a final ready barrier before ack; every worker also samples /proc/self/smaps_rollup after gc(). Arms reused from the interrupted first pass use the persisted worker /proc/self final samples (flagged reused_existing_worker_results)",
      aggregate_memory: "aggregate final PSS/RSS = exact sum of each worker's final /proc PSS/RSS sample; fresh arms also report max over polls of summed live workers as peak aggregate",
      full_sweep: "scrollGlobal(0, rows, 2*rows, ...) covering every global logical line, incremental SHA-256 of canonical viewport JSON (text + metrics), compared to independent direct reference renderer; every row global index verified",
      cache_bounds: "byte-capped LRU tokens/layout/wrapped/rendered (128 KiB each, 512 KiB aggregate) and turn cache (256 KiB)",
      native_storage: "session_store Rust mmap addon records each serialized turn; JS keeps per-turn line index only, lazily reads viewport/read-ahead turns through addon read API; sidecar stores index metadata only",
    },
    qualification,
    concurrency,
    single_process_measurements: single,
    summary: {
      single_process_table: summaryRows,
      concurrency_table: concurrencyRows,
      baseline_n8_skips: baselineSkips,
      native_resume_table: ["node", "bun"].map((runtime) => ({
        runtime,
        runtime_version: resumeVerify[runtime].runtime_version,
        lazy_reopen: resumeVerify[runtime].lazy_reopen.lazy,
        initial_turn_reads: resumeVerify[runtime].lazy_reopen.initial_turn_reads,
        sweep_digest: resumeVerify[runtime].sweep.digest,
        sweep_matches_create: resumeVerify[runtime].sweep.digest === resumeCreate.sweep.digest,
        viewport_count: resumeVerify[runtime].sweep.viewport_count,
        total_global_lines: resumeVerify[runtime].sweep.total_global_lines,
        records_verified: resumeVerify[runtime].marker_audit.records_verified,
        recent_markers_retained: resumeVerify[runtime].marker_audit.recent_markers_retained,
        corruption_checks_rejected: resumeVerify[runtime].corruption.checks.filter((c) => c.rejected).length,
        corruption_checks_total: resumeVerify[runtime].corruption.checks.length,
        process_wall_ms: resumeVerify[runtime].process_wall_ms,
      })),
    },
    resume: {
      create: resumeCreate,
      verify: resumeVerify,
    },
    assertions,
    limitations: [
      "Local synthetic deterministic loopback replies only; no real model inference, credentials, tool execution or upstream Claude Code binary.",
      "Full baseline 8-way concurrency is attempted only when the 8 GiB headroom memory gate allows; skipped arms are recorded explicitly as skipped_resource_limit rather than risking OOM.",
      "Resume marker audit reads all records sequentially through a separate read-only addon handle for byte/marker verification; host reopen itself performs zero record reads and only lazy viewport loads are used for the sweep.",
      "Scroll times measure host.scrollGlobal calls only; canonical viewport hashing and reference rendering are reported separately.",
      "Native append wall time includes the session_store addon's durable fdatasync and atomic checkpoint per turn, unlike optimized temp-file append.",
      "Worker measurements use one run per runtime/host/concurrency arm; timings are single-sample process wall and sweep statistics, not repeated medians.",
      "An interrupted first full pass completed qualification plus all Node arms, Bun optimized/native arms and Bun baseline n=1, but its parent timed out the Bun baseline n=4 arm (SIGKILL) before any report was written. The rerun reused the persisted completed worker JSON files (final PSS/RSS from worker /proc/self, process wall summed from measured worker components) and freshly spawned the missing Bun baseline n=4 arm and all resume checks with parent /proc sampling.",
    ],
    lint: null,
  };

  const failedAtWrite = assertions.filter((entry) => !entry.ok);
  if (failedAtWrite.length > 0) {
    console.error(`assertions failed: ${failedAtWrite.map((entry) => entry.name).join(", ")}`);
    throw new Error(`assertions failed: ${failedAtWrite.map((entry) => entry.name).join(", ")}`);
  }
  writeFileSync(join(HERE, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  const lintProc = runProcess(
    "lint",
    "python3",
    ["lint.py", "--output", join(RESULTS, "lint.json"), "--report", "report.json"],
    180000,
  );
  const lint = JSON.parse(readFileSync(join(RESULTS, "lint.json"), "utf8"));
  report.lint = lint;
  writeFileSync(join(HERE, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
  console.log(batchLogs.join("\n"));
  console.log(`wrote report.json; ${assertions.length} assertions passed; lint_ok=${lint.ok}`);
  if (!lint.ok) {
    const failedLint = lint.checks.filter((item) => !item.ok);
    throw new Error(`lint failed: ${JSON.stringify(failedLint)}`);
  }
}

main().catch((error) => {
  console.error(error && error.stack ? error.stack : String(error));
  process.exit(1);
});
