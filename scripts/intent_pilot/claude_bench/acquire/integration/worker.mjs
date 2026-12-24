// Coordinated long-session worker: obtains every deterministic model reply
// over a local loopback HTTP endpoint, appends it to one compatible host
// (baseline, optimized or native), performs a complete global-line viewport
// sweep verified against an independent reference digest, checks complete
// final-turn bytes, and records memory/time/cache statistics.

import {
  existsSync,
  writeFileSync,
} from "node:fs";

import { BaselineHost } from "../presentation/baseline.mjs";
import { timingStats } from "../presentation/core.mjs";
import { OptimizedHost, READ_AHEAD_LINES } from "../presentation/optimized.mjs";
import { startLoopbackEndpoint } from "./endpoint.mjs";
import { NativeHost } from "./native_host.mjs";
import { fullSweepReference } from "./reference_ext.mjs";
import {
  checkCacheCaps,
  finalResponseCheck,
  finalResponseOk,
  nowMs,
  round,
  sampleMemory,
  sweepHost,
} from "./sweep.mjs";
import {
  responseText,
  userLine,
} from "./workload_ext.mjs";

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

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function waitForFile(path, timeoutMs) {
  const started = nowMs();
  while (!existsSync(path)) {
    if (nowMs() - started > timeoutMs) {
      throw new Error(`timed out waiting for ${path}`);
    }
    await sleep(5);
  }
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const hostName = args.host ?? "optimized";
  if (!["baseline", "optimized", "native"].includes(hostName)) {
    throw new Error("--host must be baseline, optimized or native");
  }
  const session = args.session;
  if (typeof session !== "string") throw new Error("--session is required");
  const turns = Number(args.turns ?? 650);
  const lines = Number(args.lines ?? 1000);
  const rows = Number(args.rows ?? 40);
  const cols = Number(args.cols ?? 120);
  const tabWidth = 8;
  for (const [name, value] of Object.entries({ turns, lines, rows, cols })) {
    if (!Number.isSafeInteger(value) || value < 0) {
      throw new Error(`invalid ${name}`);
    }
  }
  if (rows <= 0 || cols <= 0) throw new Error("rows and cols must be positive");
  const outputPath = args.output;
  if (!outputPath) throw new Error("--output is required");
  const ackTimeoutMs = Number(args.ackTimeoutMs ?? 120000);

  const isBun = typeof globalThis.Bun !== "undefined";
  const runtime = isBun ? "bun" : "node";
  const runtimeVersion = isBun ? globalThis.Bun.version : process.version;

  const endpointStarted = nowMs();
  const endpoint = await startLoopbackEndpoint({ turns, lines });
  const endpointReadyMs = round(nowMs() - endpointStarted, 3);
  let host = null;
  const appendTimes = [];
  const fetchTimes = [];
  let finalSweep = null;
  let referenceSweep = null;
  let finalResponse = null;
  let result = null;
  try {
    if (hostName === "baseline") {
      host = new BaselineHost({ rows, cols, tabWidth });
    } else if (hostName === "optimized") {
      host = new OptimizedHost({ rows, cols, tabWidth });
    } else {
      host = new NativeHost({
        rows,
        cols,
        tabWidth,
        ...(typeof args["store-path"] === "string" ? { path: args["store-path"] } : {}),
      });
    }

    const loopStarted = nowMs();
    for (let turn = 0; turn < turns; turn += 1) {
      const user = userLine(session, turn);
      const fetchStarted = nowMs();
      const response = await fetch(endpoint.url, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ session, turn, user }),
      });
      if (!response.ok) {
        throw new Error(`endpoint HTTP ${response.status} at turn ${turn}`);
      }
      const payload = await response.json();
      fetchTimes.push(nowMs() - fetchStarted);
      if (
        payload.session !== session ||
        payload.turn !== turn ||
        payload.user !== user ||
        typeof payload.assistant !== "string" ||
        payload.assistant !== responseText(session, turn, lines)
      ) {
        throw new Error(`endpoint reply mismatch at turn ${turn}`);
      }
      const appendStarted = nowMs();
      host.appendTurn({ turn, user: payload.user, assistant: payload.assistant });
      appendTimes.push(nowMs() - appendStarted);
    }
    const fetchAppendWallMs = round(nowMs() - loopStarted, 3);

    const sweepStarted = nowMs();
    finalSweep = sweepHost({ host, session, turns, lines, rows });
    const hostSweepElapsedMs = round(nowMs() - sweepStarted, 3);
    referenceSweep = fullSweepReference({
      session,
      turnCount: turns,
      lines,
      rows,
      cols,
      tabWidth,
    });
    if (
      finalSweep.digest !== referenceSweep.digest ||
      !finalSweep.all_global_lines_covered ||
      !referenceSweep.allLinesCovered
    ) {
      throw new Error(
        `sweep qualification failed for ${session}: host=${finalSweep.digest} reference=${referenceSweep.digest}`,
      );
    }

    finalResponse = finalResponseCheck({ host, session, turns, lines });
    if (!finalResponseOk(finalResponse)) {
      throw new Error(`complete final response check failed for ${session}`);
    }

    const cacheStats = host.cacheStats();
    const cacheCaps = checkCacheCaps(cacheStats);
    if (!cacheCaps.ok) {
      throw new Error(`cache cap violated: ${JSON.stringify(cacheCaps.detail.problems)}`);
    }
    const memory = sampleMemory();
    const diskStats = host.diskStats();
    const retained = typeof host.retainedStats === "function" ? host.retainedStats() : null;
    const work = host.work ? { ...host.work } : null;
    const boundedWork =
      hostName === "baseline"
        ? null
        : {
            max_parsed_lines_per_scroll: finalSweep.max_parsed_lines_per_scroll,
            max_turns_per_scroll: finalSweep.max_turns_per_scroll,
            parsed_lines_bound: rows + READ_AHEAD_LINES,
            parsed_lines_bounded:
              finalSweep.max_parsed_lines_per_scroll <= rows + READ_AHEAD_LINES,
            turns_bounded: finalSweep.max_turns_per_scroll <= 2,
          };
    if (boundedWork && (!boundedWork.parsed_lines_bounded || !boundedWork.turns_bounded)) {
      throw new Error(
        `bounded work violated for ${session}: ${JSON.stringify(boundedWork)}`,
      );
    }

    result = {
      schema: "ozma.claude_bench.acquire.integration.worker/1",
      host: hostName,
      runtime,
      runtime_version: runtimeVersion,
      pid: process.pid,
      session,
      workload: { turns, lines, rows, cols, tabWidth },
      endpoint: {
        loopback: true,
        port: endpoint.port,
        hits: endpoint.hits.count,
        distinct_turns: endpoint.hits.turns_seen.size,
      },
      setup_ms: endpointReadyMs,
      fetch_append_wall_ms: fetchAppendWallMs,
      append_ms: timingStats(appendTimes),
      fetch_ms: timingStats(fetchTimes),
      sweep: {
        ...finalSweep,
        host_wall_ms: hostSweepElapsedMs,
        scroll_sweep_ms: finalSweep.scroll_ms,
        reference_digest: referenceSweep.digest,
        reference_match: finalSweep.digest === referenceSweep.digest,
        reference_elapsed_ms: round(referenceSweep.elapsedMs, 3),
        reference_all_lines_covered: referenceSweep.allLinesCovered,
        reference_viewport_count: referenceSweep.viewportCount,
      },
      final_response: finalResponse,
      memory,
      retained,
      cache: cacheStats,
      cache_caps_ok: cacheCaps.ok,
      work,
      bounded_work: boundedWork,
      disk: diskStats,
      complete: true,
    };
    writeFileSync(outputPath, `${JSON.stringify(result, null, 2)}\n`);
    console.log(
      `${runtime} ${hostName} session=${session}: turns=${turns} ` +
        `fetch_append_ms=${fetchAppendWallMs} sweep_ms=${finalSweep.scroll_total_ms} ` +
        `digest=${finalSweep.digest.slice(0, 16)} pss_kib=${memory.pss_kib} ` +
        `heap_mib=${memory.heap_used_mib} cache_peak=${cacheStats ? cacheStats.peakTotalBytes : "n/a"}`,
    );
    if (typeof args["ready-file"] === "string") {
      writeFileSync(args["ready-file"], `${process.pid}\n`);
      if (typeof args["ack-file"] !== "string") {
        throw new Error("--ready-file requires --ack-file");
      }
      await waitForFile(args["ack-file"], ackTimeoutMs);
    }
  } finally {
    if (host !== null) host.close();
    await endpoint.close();
  }
}

main().catch((error) => {
  console.error(error && error.stack ? error.stack : String(error));
  process.exit(1);
});
