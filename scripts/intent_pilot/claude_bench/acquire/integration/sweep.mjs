// Shared integration helpers: complete global viewport sweep, final response
// byte qualification, cache-cap checks and /proc memory sampling.

import { createHash } from "node:crypto";

import {
  canonicalViewport,
  countLines,
  readSmapsRollup,
  sha256Text,
  timingStats,
} from "../presentation/core.mjs";
import {
  referenceStartGlobalLine,
} from "./reference_ext.mjs";
import {
  expectedCounts,
  responseText,
  sessionMarker,
  userLine,
} from "./workload_ext.mjs";

export function nowMs() {
  return Number(process.hrtime.bigint()) / 1e6;
}

export function round(value, places = 3) {
  const factor = 10 ** places;
  return Math.round(value * factor) / factor;
}

export function sampleMemory() {
  if (typeof globalThis.gc !== "function") {
    throw new Error("run with --expose-gc so live heap can be measured after gc()");
  }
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

export function checkCacheCaps(cacheStats) {
  if (cacheStats === null) return { ok: true, detail: null };
  const problems = [];
  if (cacheStats.totalBytes > cacheStats.maxCacheBytes) problems.push("totalBytes");
  if (cacheStats.peakTotalBytes > cacheStats.maxCacheBytes) problems.push("peakTotalBytes");
  for (const [name, cache] of Object.entries(cacheStats.caches)) {
    if (cache.bytes > cache.maxBytes) problems.push(`${name}.bytes`);
    if (cache.peakBytes > cache.maxBytes) problems.push(`${name}.peakBytes`);
  }
  const turn = cacheStats.turnCache;
  if (turn.bytes > turn.maxBytes) problems.push("turnCache.bytes");
  if (turn.peakBytes > turn.maxBytes) problems.push("turnCache.peakBytes");
  return { ok: problems.length === 0, detail: { problems, cacheStats } };
}

export function sweepHost({ host, session, turns, lines, rows }) {
  const hash = createHash("sha256");
  const times = [];
  let viewportCount = 0;
  let coveredRows = 0;
  let maxRowsInLine = 0;
  let maxParsedLinesPerScroll = 0;
  let maxTurnsPerScroll = 0;
  let maxTurnReadsPerScroll = 0;
  let mapContinuous = true;
  let paginationOk = true;
  const totalLines = host.totalLines;
  const hasWork = host.work !== undefined && host.work !== null;
  for (let globalLine = 0; globalLine < totalLines; globalLine += rows) {
    const parsedBefore = hasWork ? host.work.parsedLines : 0;
    const turnsBefore = hasWork ? host.work.windowTurns : 0;
    const readsBefore = hasWork ? host.work.turnReads : 0;
    const started = nowMs();
    const viewport = host.scrollGlobal(globalLine);
    times.push(nowMs() - started);
    if (hasWork) {
      const parsedDelta = host.work.parsedLines - parsedBefore;
      const turnsDelta = host.work.windowTurns - turnsBefore;
      const readsDelta = host.work.turnReads - readsBefore;
      if (parsedDelta > maxParsedLinesPerScroll) maxParsedLinesPerScroll = parsedDelta;
      if (turnsDelta > maxTurnsPerScroll) maxTurnsPerScroll = turnsDelta;
      if (readsDelta > maxTurnReadsPerScroll) maxTurnReadsPerScroll = readsDelta;
    }
    hash.update(JSON.stringify(canonicalViewport(viewport)));
    hash.update("\n");
    viewportCount += 1;
    coveredRows += viewport.lines.length;
    if (viewport.startGlobalLine !== globalLine) paginationOk = false;
    const expectedRows = Math.min(rows, totalLines - globalLine);
    if (viewport.lines.length !== expectedRows) paginationOk = false;
    for (let r = 0; r < viewport.lines.length; r += 1) {
      const row = viewport.lines[r];
      if (row.rowsInLine > maxRowsInLine) maxRowsInLine = row.rowsInLine;
      const rowGlobal =
        referenceStartGlobalLine(row.turn, lines) + row.line;
      if (rowGlobal !== globalLine + r) mapContinuous = false;
    }
  }
  if (viewportCount !== Math.ceil(totalLines / rows)) paginationOk = false;
  return {
    digest: hash.digest("hex"),
    total_global_lines: totalLines,
    rendered_rows: coveredRows,
    viewport_count: viewportCount,
    step_rows: rows,
    expected_viewport_count: Math.ceil(totalLines / rows),
    pagination_ok: paginationOk,
    all_global_lines_covered:
      mapContinuous && paginationOk && coveredRows === totalLines,
    max_rows_in_line: maxRowsInLine,
    max_parsed_lines_per_scroll: maxParsedLinesPerScroll,
    max_turns_per_scroll: maxTurnsPerScroll,
    max_turn_reads_per_scroll: maxTurnReadsPerScroll,
    scroll_ms: timingStats(times),
    scroll_total_ms: round(times.reduce((sum, value) => sum + value, 0), 3),
  };
}

export function readStoredTurn(host, index) {
  if (Array.isArray(host.turns) && host.turns[index]) {
    const t = host.turns[index];
    return { turn: t.turn, user: t.user, assistant: t.assistant };
  }
  return host.readTurn(index);
}

export function finalResponseCheck({ host, session, turns, lines }) {
  const last = turns - 1;
  const record = readStoredTurn(host, last);
  const expectedUser = userLine(session, last);
  const expectedAssistant = responseText(session, last, lines);
  const userLineMatches = record.user === expectedUser;
  const exactBytesMatch = record.assistant === expectedAssistant;
  const assistantBytes = Buffer.byteLength(record.assistant, "utf8");
  const expectedBytes = Buffer.byteLength(expectedAssistant, "utf8");
  const assistantLines = record.assistant.split("\n");
  const codeLines = assistantLines.filter((line) =>
    line.startsWith(`const record_${last}_`),
  ).length;
  const markerLine = assistantLines[assistantLines.length - 1];
  const expectedMarkerLine = `ENDREPLY${String(last).padStart(4, "0")} ${sessionMarker(session)}`;
  const expectedCount = expectedCounts(last, lines);
  const assistantActualCounts = {
    assistantLines: assistantLines.length,
    logicalLines: countLines(record.assistant) + 1,
    codeLines,
  };
  return {
    final_turn: last,
    user_line: record.user,
    marker_line: markerLine,
    assistant_sha256: sha256Text(record.assistant),
    expected_assistant_sha256: sha256Text(expectedAssistant),
    assistant_bytes: assistantBytes,
    expected_assistant_bytes: expectedBytes,
    byte_length_match: assistantBytes === expectedBytes,
    user_line_matches: userLineMatches,
    exact_bytes_match: exactBytesMatch,
    marker_line_matches: markerLine === expectedMarkerLine,
    starts_with_fence: record.assistant.startsWith("```ts\n"),
    has_ctmark_on_user_line: record.user.startsWith(`CTXMARK_${String(last).padStart(4, "0")}`),
    session_marker_on_user_line: record.user.includes(sessionMarker(session)),
    session_marker_on_marker_line: markerLine.includes(sessionMarker(session)),
    code_lines: codeLines,
    expected_code_lines: expectedCount.codeLines,
    assistant_lines: assistantLines.length,
    expected_assistant_lines: expectedCount.assistantLines,
    logical_lines: assistantActualCounts.logicalLines,
    expected_logical_lines: expectedCount.logicalLines,
    counts_match:
      codeLines === expectedCount.codeLines &&
      assistantLines.length === expectedCount.assistantLines &&
      assistantActualCounts.logicalLines === expectedCount.logicalLines,
  };
}

export function finalResponseOk(check) {
  return (
    check.exact_bytes_match === true &&
    check.user_line_matches === true &&
    check.byte_length_match === true &&
    check.marker_line_matches === true &&
    check.starts_with_fence === true &&
    check.has_ctmark_on_user_line === true &&
    check.session_marker_on_user_line === true &&
    check.session_marker_on_marker_line === true &&
    check.counts_match === true
  );
}
