// Full output qualification: drives baseline, optimized and native hosts with
// identical loopback-generated replies, checks hover at every append step, then
// performs a complete global-line viewport sweep (step = visible rows) and
// compares every viewport byte/metrics across all three hosts and the
// independent direct reference renderer. Also checks complete final-turn bytes.

import { writeFileSync } from "node:fs";

import { BaselineHost } from "../presentation/baseline.mjs";
import { canonicalViewport } from "../presentation/core.mjs";
import { OptimizedHost } from "../presentation/optimized.mjs";
import { startLoopbackEndpoint } from "./endpoint.mjs";
import { NativeHost } from "./native_host.mjs";
import {
  createReferenceRenderer,
  createViewportHasher,
  hashViewport,
  referenceStartGlobalLine,
  referenceTotalLines,
} from "./reference_ext.mjs";
import {
  finalResponseCheck,
  finalResponseOk,
  nowMs,
  round,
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

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const turns = Number(args.turns ?? 650);
  const lines = Number(args.lines ?? 1000);
  const rows = Number(args.rows ?? 40);
  const cols = Number(args.cols ?? 120);
  const tabWidth = 8;
  const session = typeof args.session === "string" ? args.session : "qualification";
  const outputPath = args.output;
  if (!outputPath) throw new Error("--output is required");
  const isBun = typeof globalThis.Bun !== "undefined";
  const runtime = isBun ? "bun" : "node";
  const runtimeVersion = isBun ? globalThis.Bun.version : process.version;

  const started = nowMs();
  const endpoint = await startLoopbackEndpoint({ turns, lines });
  const hosts = {
    baseline: new BaselineHost({ rows, cols, tabWidth }),
    optimized: new OptimizedHost({ rows, cols, tabWidth }),
    native: new NativeHost({ rows, cols, tabWidth }),
  };
  let result = null;
  try {
    let stepMismatches = 0;
    let stepsChecked = 0;
    const appendStarted = nowMs();
    for (let turn = 0; turn < turns; turn += 1) {
      const user = userLine(session, turn);
      const response = await fetch(endpoint.url, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ session, turn, user }),
      });
      if (!response.ok) throw new Error(`endpoint HTTP ${response.status}`);
      const payload = await response.json();
      if (
        payload.session !== session ||
        payload.turn !== turn ||
        payload.user !== user ||
        typeof payload.assistant !== "string" ||
        payload.assistant !== responseText(session, turn, lines)
      ) {
        throw new Error(`endpoint payload mismatch at turn ${turn}`);
      }
      for (const [name, host] of Object.entries(hosts)) {
        host.appendTurn({ turn, user: payload.user, assistant: payload.assistant });
        if (host.turnCount !== turn + 1) {
          throw new Error(`${name} turnCount mismatch at turn ${turn}`);
        }
      }
      const lineCounts = Object.fromEntries(
        Object.entries(hosts).map(([name, host]) => [name, host.totalLines]),
      );
      const uniqueLineCounts = new Set(Object.values(lineCounts));
      if (uniqueLineCounts.size !== 1) {
        throw new Error(`totalLines mismatch at turn ${turn}: ${JSON.stringify(lineCounts)}`);
      }
      const lastGlobal = lineCounts.baseline - 1;
      const renderer = createReferenceRenderer({
        session,
        turnCount: turn + 1,
        lines,
        rows,
        cols,
        tabWidth,
      });
      const referenceView = JSON.stringify(
        canonicalViewport(renderer.viewportAtGlobal(lastGlobal)),
      );
      for (const [name, host] of Object.entries(hosts)) {
        const view = JSON.stringify(canonicalViewport(host.scrollGlobal(lastGlobal)));
        if (view !== referenceView) {
          stepMismatches += 1;
          throw new Error(`step viewport mismatch at turn ${turn} host=${name}`);
        }
      }
      stepsChecked += 1;
    }
    const appendWallMs = round(nowMs() - appendStarted, 3);

    const sweepStarted = nowMs();
    const totalLines = hosts.baseline.totalLines;
    const referenceTotal = referenceTotalLines(turns, lines);
    if (totalLines !== referenceTotal) {
      throw new Error(`total line count ${totalLines} != reference ${referenceTotal}`);
    }
    const hashes = {
      baseline: createViewportHasher(),
      optimized: createViewportHasher(),
      native: createViewportHasher(),
      reference: createViewportHasher(),
    };
    const renderer = createReferenceRenderer({
      session,
      turnCount: turns,
      lines,
      rows,
      cols,
      tabWidth,
    });
    let viewportCount = 0;
    let coveredRows = 0;
    let maxRowsInLine = 0;
    let coverageOk = true;
    let mismatchCount = 0;
    const sweepTimes = { baseline: [], optimized: [], native: [] };
    const firstMismatch = [];
    for (let globalLine = 0; globalLine < totalLines; globalLine += rows) {
      const views = {};
      for (const name of ["baseline", "optimized", "native"]) {
        const before = nowMs();
        views[name] = hosts[name].scrollGlobal(globalLine);
        sweepTimes[name].push(nowMs() - before);
      }
      const refView = renderer.viewportAtGlobal(globalLine);
      views.reference = refView;
      const serialized = {};
      for (const name of Object.keys(views)) {
        const canonical = canonicalViewport(views[name]);
        serialized[name] = JSON.stringify(canonical);
        hashViewport(hashes[name], views[name]);
      }
      const base = serialized.baseline;
      for (const name of ["optimized", "native", "reference"]) {
        if (serialized[name] !== base) {
          mismatchCount += 1;
          if (firstMismatch.length < 5) {
            firstMismatch.push({
              globalLine,
              host: name,
              baselineRows: views.baseline.lines.length,
              otherRows: views[name].lines.length,
            });
          }
        }
      }
      viewportCount += 1;
      const expectedRows = Math.min(rows, totalLines - globalLine);
      for (const name of ["baseline", "optimized", "native", "reference"]) {
        const view = views[name];
        if (
          view.startGlobalLine !== globalLine ||
          view.lines.length !== expectedRows
        ) {
          coverageOk = false;
        }
        for (let r = 0; r < view.lines.length; r += 1) {
          const row = view.lines[r];
          if (row.rowsInLine > maxRowsInLine && name === "baseline") {
            maxRowsInLine = row.rowsInLine;
          }
          if (
            referenceStartGlobalLine(row.turn, lines) + row.line !==
            globalLine + r
          ) {
            coverageOk = false;
          }
        }
      }
      if (views.baseline.lines.length !== expectedRows) coverageOk = false;
      coveredRows += views.baseline.lines.length;
    }
    const sweepWallMs = round(nowMs() - sweepStarted, 3);
    if (viewportCount !== Math.ceil(totalLines / rows)) coverageOk = false;
    coverageOk = coverageOk && coveredRows === totalLines;

    const digests = Object.fromEntries(
      Object.entries(hashes).map(([name, hash]) => [name, hash.digest("hex")]),
    );
    const digestValues = Object.values(digests);
    const allDigestsEqual = digestValues.every((value) => value === digestValues[0]);
    if (!allDigestsEqual || mismatchCount !== 0 || !coverageOk) {
      throw new Error(
        `sweep mismatch: digests=${JSON.stringify(digests)} mismatches=${mismatchCount} coverage=${coverageOk}`,
      );
    }

    const finalResponses = {};
    for (const [name, host] of Object.entries(hosts)) {
      finalResponses[name] = finalResponseCheck({ host, session, turns, lines });
    }
    const finalOk = Object.values(finalResponses).every(finalResponseOk);
    const finalShas = new Set(
      Object.values(finalResponses).map((item) => item.assistant_sha256),
    );
    if (!finalOk || finalShas.size !== 1) {
      throw new Error("complete final response qualification failed");
    }

    const nativeCache = hosts.native.cacheStats();
    const optimizedCache = hosts.optimized.cacheStats();
    result = {
      schema: "ozma.claude_bench.acquire.integration.qualification/1",
      runtime,
      runtime_version: runtimeVersion,
      pid: process.pid,
      session,
      workload: { turns, lines, rows, cols, tabWidth },
      endpoint: {
        loopback: true,
        hits: endpoint.hits.count,
        distinct_turns: endpoint.hits.turns_seen.size,
        distinct_sessions: endpoint.hits.sessions_seen.size,
      },
      wall_ms: round(nowMs() - started, 3),
      append_all_hosts_wall_ms: appendWallMs,
      per_append_steps: {
        steps_checked: stepsChecked,
        expected_steps: turns,
        last_global_line_mismatches: stepMismatches,
      },
      sweep: {
        total_global_lines: totalLines,
        rendered_rows_covered: coveredRows,
        viewport_count: viewportCount,
        expected_viewport_count: Math.ceil(totalLines / rows),
        step_rows: rows,
        all_global_lines_covered: coverageOk,
        max_rows_in_line: maxRowsInLine,
        mismatches: mismatchCount,
        first_mismatch: firstMismatch,
        digests,
        all_digests_equal: allDigestsEqual,
        reference_digest: digests.reference,
        sweep_wall_ms: sweepWallMs,
        scroll_ms: Object.fromEntries(
          Object.entries(sweepTimes).map(([name, values]) => [
            name,
            {
              total_ms: round(values.reduce((a, b) => a + b, 0), 3),
              median_ms: round([...values].sort((a, b) => a - b)[Math.floor(values.length / 2)], 3),
            },
          ]),
        ),
        line_counts: Object.fromEntries(
          Object.entries(hosts).map(([name, host]) => [name, host.totalLines]),
        ),
        reference_line_count: referenceTotal,
      },
      final_response: {
        all_hosts_exact_bytes_match: finalOk,
        same_digest: finalShas.size === 1,
        expected_sha256: finalResponses.baseline.expected_assistant_sha256,
        assistant_bytes: finalResponses.baseline.assistant_bytes,
        code_lines: finalResponses.baseline.code_lines,
        assistant_lines: finalResponses.baseline.assistant_lines,
        marker_line: finalResponses.baseline.marker_line,
        user_line: finalResponses.baseline.user_line,
        hosts: finalResponses,
      },
      cache_after_sweep: {
        optimized: optimizedCache,
        native: nativeCache,
      },
    };
    writeFileSync(outputPath, `${JSON.stringify(result, null, 2)}\n`);
    console.log(
      `${runtime} qualify session=${session}: lines=${totalLines} viewports=${viewportCount} ` +
        `steps=${stepsChecked} mismatches=${mismatchCount} digest=${digests.baseline.slice(0, 16)} ` +
        `final_sha=${finalResponses.baseline.assistant_sha256.slice(0, 16)} wall_ms=${result.wall_ms}`,
    );
  } finally {
    for (const host of Object.values(hosts)) host.close();
    await endpoint.close();
  }
}

main().catch((error) => {
  console.error(error && error.stack ? error.stack : String(error));
  process.exit(1);
});
