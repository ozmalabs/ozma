// Native host resume check. `--mode create` runs 650 loopback turns into a
// persistent session_store transcript and records the expected full-sweep
// digest and final bytes. `--mode verify` runs in a fresh process, confirms
// zero record reads on reopen, repeats the complete viewport sweep, audits all
// persisted marker/response bytes, and verifies corrupted copies are rejected.

import { createRequire } from "node:module";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { startLoopbackEndpoint } from "./endpoint.mjs";
import { NativeHost } from "./native_host.mjs";
import { fullSweepReference } from "./reference_ext.mjs";
import {
  finalResponseCheck,
  finalResponseOk,
  nowMs,
  round,
  sampleMemory,
  sweepHost,
} from "./sweep.mjs";
import {
  responseText,
  sessionMarker,
  userLine,
} from "./workload_ext.mjs";

const require = createRequire(import.meta.url);
const HERE = dirname(fileURLToPath(import.meta.url));
const addon = require(resolve(HERE, "..", "session_store", "index.cjs"));
const FILES = ["transcript.ozst", "transcript.ozst.checkpoint", "transcript.ozst.index.json"];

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

async function createMode(config) {
  const { storeDir, expectedPath, outputPath, session, turns, lines, rows, cols, tabWidth } = config;
  rmSync(storeDir, { recursive: true, force: true });
  mkdirSync(storeDir, { recursive: true });
  const transcriptPath = join(storeDir, "transcript.ozst");
  const endpoint = await startLoopbackEndpoint({ turns, lines });
  const host = new NativeHost({ path: transcriptPath, rows, cols, tabWidth });
  let output = null;
  try {
    const started = nowMs();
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
        payload.assistant !== responseText(session, turn, lines)
      ) {
        throw new Error(`endpoint reply mismatch at turn ${turn}`);
      }
      host.appendTurn({ turn, user: payload.user, assistant: payload.assistant });
    }
    const appendWallMs = round(nowMs() - started, 3);
    const sweep = sweepHost({ host, session, turns, lines, rows });
    const reference = fullSweepReference({
      session,
      turnCount: turns,
      lines,
      rows,
      cols,
      tabWidth,
    });
    if (sweep.digest !== reference.digest || !sweep.all_global_lines_covered) {
      throw new Error("create-mode sweep mismatch");
    }
    const finalResponse = finalResponseCheck({ host, session, turns, lines });
    if (!finalResponseOk(finalResponse)) {
      throw new Error("create-mode final response mismatch");
    }
    const disk = host.diskStats();
    const expected = {
      schema: "ozma.claude_bench.acquire.integration.resume_expected/1",
      session,
      workload: { turns, lines, rows, cols, tabWidth },
      total_lines: sweep.total_global_lines,
      viewport_count: sweep.viewport_count,
      step_rows: rows,
      sweep_digest: sweep.digest,
      reference_digest: reference.digest,
      final_response_sha256: finalResponse.assistant_sha256,
      final_user_line: finalResponse.user_line,
      final_marker_line: finalResponse.marker_line,
      final_response_bytes: finalResponse.assistant_bytes,
      final_code_lines: finalResponse.code_lines,
      transcript: {
        bytes: disk.transcriptBytes,
        records: disk.recordCount,
        generation: disk.storeStats.generation,
        sidecar_bytes: disk.sidecarBytes,
      },
    };
    writeFileSync(expectedPath, `${JSON.stringify(expected, null, 2)}\n`);
    output = {
      schema: "ozma.claude_bench.acquire.integration.resume/1",
      mode: "create",
      pid: process.pid,
      session,
      append_wall_ms: appendWallMs,
      sweep,
      reference_digest: reference.digest,
      final_response: finalResponse,
      disk,
      files: Object.fromEntries(
        FILES.map((name) => {
          const path = join(storeDir, name);
          return [name, existsSync(path) ? statSync(path).size : null];
        }),
      ),
      expected_path: expectedPath,
    };
  } finally {
    host.close();
    await endpoint.close();
  }
  writeFileSync(outputPath, `${JSON.stringify(output, null, 2)}\n`);
  console.log(
    `resume create session=${session}: lines=${output.sweep.total_global_lines} ` +
      `viewports=${output.sweep.viewport_count} digest=${output.sweep.digest.slice(0, 16)} ` +
      `records=${output.disk.recordCount} transcript_bytes=${output.disk.transcriptBytes}`,
  );
}

function copyStore(sourceDir, destinationDir) {
  mkdirSync(destinationDir, { recursive: true });
  for (const name of FILES) {
    const source = join(sourceDir, name);
    if (existsSync(source)) {
      writeFileSync(join(destinationDir, name), readFileSync(source));
    }
  }
}

function expectRejected(label, sourceDir, mutate, config) {
  const base = existsSync("/tmp/opencode") ? "/tmp/opencode" : tmpdir();
  const tempDir = mkdtempSync(join(base, "ozma-resume-corrupt-"));
  const copyDir = join(tempDir, "store");
  let rejected = false;
  let errorMessage = null;
  let handleOpened = false;
  try {
    copyStore(sourceDir, copyDir);
    mutate(copyDir);
    let host = null;
    try {
      host = new NativeHost({
        path: join(copyDir, "transcript.ozst"),
        rows: config.rows,
        cols: config.cols,
        tabWidth: config.tabWidth,
      });
      handleOpened = true;
    } catch (error) {
      rejected = true;
      errorMessage = String(error && error.message ? error.message : error);
    } finally {
      if (host !== null) host.close();
    }
  } finally {
    rmSync(tempDir, { recursive: true, force: true });
  }
  return { name: label, rejected, opened: handleOpened, error: errorMessage };
}

function verifyMode(config) {
  const { storeDir, expectedPath, outputPath, runtime, runtimeVersion } = config;
  const expected = JSON.parse(readFileSync(expectedPath, "utf8"));
  const { session, turns, lines, rows, cols, tabWidth } = {
    session: expected.session,
    turns: expected.workload.turns,
    lines: expected.workload.lines,
    rows: expected.workload.rows,
    cols: expected.workload.cols,
    tabWidth: expected.workload.tabWidth,
  };
  const transcriptPath = join(storeDir, "transcript.ozst");
  const originalFiles = Object.fromEntries(
    FILES.map((name) => {
      const path = join(storeDir, name);
      return [name, existsSync(path) ? statSync(path).size : null];
    }),
  );
  const host = new NativeHost({ path: transcriptPath, rows, cols, tabWidth });
  let output = null;
  try {
    const initialWork = { ...host.work };
    const initialTurnCacheEntries = host.turnCache.map.size;
    const initialCacheEntries = Object.fromEntries(
      Object.entries(host.cacheStats().caches).map(([name, cache]) => [name, cache.entries]),
    );
    const lazyReopen = {
      existing_on_open: host.existed,
      initial_records: host.initialRecords,
      initial_turn_reads: initialWork.turnReads,
      initial_parsed_lines: initialWork.parsedLines,
      initial_turn_cache_entries: initialTurnCacheEntries,
      initial_cache_entries: initialCacheEntries,
      lazy: initialWork.turnReads === 0 &&
        initialWork.parsedLines === 0 &&
        initialTurnCacheEntries === 0 &&
        Object.values(initialCacheEntries).every((value) => value === 0),
    };
    if (!lazyReopen.lazy) throw new Error("reopen eagerly read transcript records");
    if (host.turnCount !== turns) throw new Error(`turnCount ${host.turnCount} != ${turns}`);
    if (host.totalLines !== expected.total_lines) {
      throw new Error(`totalLines ${host.totalLines} != ${expected.total_lines}`);
    }

    const sweepStarted = nowMs();
    const sweep = sweepHost({ host, session, turns, lines, rows });
    const sweepWallMs = round(nowMs() - sweepStarted, 3);
    const reference = fullSweepReference({
      session,
      turnCount: turns,
      lines,
      rows,
      cols,
      tabWidth,
    });
    const sweepMatchesExpected =
      sweep.digest === expected.sweep_digest &&
      sweep.digest === expected.reference_digest &&
      sweep.digest === reference.digest &&
      sweep.total_global_lines === expected.total_lines &&
      sweep.viewport_count === expected.viewport_count &&
      sweep.all_global_lines_covered;
    if (!sweepMatchesExpected) {
      throw new Error(
        `resume sweep mismatch host=${sweep.digest} expected=${expected.sweep_digest}`,
      );
    }

    const finalResponse = finalResponseCheck({ host, session, turns, lines });
    const finalMatchesExpected =
      finalResponseOk(finalResponse) &&
      finalResponse.assistant_sha256 === expected.final_response_sha256 &&
      finalResponse.marker_line === expected.final_marker_line &&
      finalResponse.user_line === expected.final_user_line &&
      finalResponse.assistant_bytes === expected.final_response_bytes &&
      finalResponse.code_lines === expected.final_code_lines;
    if (!finalMatchesExpected) throw new Error("resume final response mismatch");
    const firstRecord = host.readTurn(0);
    const firstTurnOk =
      firstRecord.user === userLine(session, 0) &&
      firstRecord.assistant === responseText(session, 0, lines);

    // Full persisted-content audit through a separate read-only store handle.
    const auditHandle = addon.open(transcriptPath);
    const audit = {
      records_expected: turns,
      records_verified: 0,
      bytes_read: 0,
      all_record_bytes_match: true,
      all_turns_sequential: true,
      ctmarks: [],
      endreplies: [],
      recent_markers: [],
      session_markers: new Set(),
      first_turn_ok: firstTurnOk,
    };
    try {
      const records = addon.count(auditHandle);
      if (records !== turns) throw new Error(`audit record count ${records} != ${turns}`);
      for (let seq = 0; seq < records; seq += 1) {
        const raw = addon.read(auditHandle, seq);
        audit.bytes_read += Buffer.byteLength(raw, "utf8");
        const record = JSON.parse(raw);
        if (record.turn !== seq) audit.all_turns_sequential = false;
        const expectedUser = userLine(session, seq);
        const expectedAssistant = responseText(session, seq, lines);
        if (record.user !== expectedUser || record.assistant !== expectedAssistant) {
          audit.all_record_bytes_match = false;
        }
        const ctmatch = /CTXMARK_\d{4}/.exec(record.user);
        const endmatch = /ENDREPLY\d{4}/.exec(record.assistant);
        audit.ctmarks.push(ctmatch ? ctmatch[0] : null);
        audit.endreplies.push(endmatch ? endmatch[0] : null);
        for (const match of raw.matchAll(/SESSIONMARK_[A-Za-z0-9_-]+/g)) {
          audit.session_markers.add(match[0]);
        }
        if (seq >= records - 50) {
          audit.recent_markers.push({
            turn: seq,
            ctmark: ctmatch ? ctmatch[0] : null,
            endreply: endmatch ? endmatch[0] : null,
            marker_line: record.assistant.split("\n").at(-1),
          });
        }
        audit.records_verified += 1;
      }
    } finally {
      addon.close(auditHandle);
    }
    const expectedCtmarks = Array.from({ length: turns }, (_, i) => `CTXMARK_${String(i).padStart(4, "0")}`);
    const expectedEndreplies = Array.from({ length: turns }, (_, i) => `ENDREPLY${String(i).padStart(4, "0")}`);
    const recentRetained =
      audit.recent_markers.length === Math.min(50, turns) &&
      audit.recent_markers.every((item) => {
        const pad = String(item.turn).padStart(4, "0");
        return (
          item.ctmark === `CTXMARK_${pad}` &&
          item.endreply === `ENDREPLY${pad}` &&
          item.marker_line === `ENDREPLY${pad} ${sessionMarker(session)}`
        );
      });
    const ctmarkSetOk = JSON.stringify(audit.ctmarks) === JSON.stringify(expectedCtmarks);
    const endreplySetOk = JSON.stringify(audit.endreplies) === JSON.stringify(expectedEndreplies);
    const sessionMarkerSetOk =
      audit.session_markers.size === 1 &&
      audit.session_markers.has(sessionMarker(session));
    const markerAudit = {
      records_verified: audit.records_verified,
      bytes_read: audit.bytes_read,
      all_record_bytes_match: audit.all_record_bytes_match,
      all_turns_sequential: audit.all_turns_sequential,
      ctmark_count: audit.ctmarks.filter(Boolean).length,
      ctmark_set_ok: ctmarkSetOk,
      endreply_count: audit.endreplies.filter(Boolean).length,
      endreply_set_ok: endreplySetOk,
      recent_count: audit.recent_markers.length,
      recent_markers_retained: recentRetained,
      recent_markers: audit.recent_markers.slice(-5),
      session_markers: [...audit.session_markers],
      session_marker_set_ok: sessionMarkerSetOk,
      first_turn_ok: audit.first_turn_ok,
    };
    if (
      !markerAudit.all_record_bytes_match ||
      !markerAudit.all_turns_sequential ||
      !markerAudit.ctmark_set_ok ||
      !markerAudit.endreply_set_ok ||
      !markerAudit.recent_markers_retained ||
      !markerAudit.session_marker_set_ok ||
      !markerAudit.first_turn_ok
    ) {
      throw new Error(`resume marker audit failed: ${JSON.stringify(markerAudit)}`);
    }

    const corruptConfig = { rows, cols, tabWidth };
    const corruption = [];
    corruption.push(
      expectRejected(
        "payload_byte_flip",
        storeDir,
        (dir) => {
          const path = join(dir, "transcript.ozst");
          const bytes = readFileSync(path);
          bytes[140] = bytes[140] ^ 0xff;
          writeFileSync(path, bytes);
        },
        corruptConfig,
      ),
    );
    corruption.push(
      expectRejected(
        "checkpoint_digest_flip",
        storeDir,
        (dir) => {
          const path = join(dir, "transcript.ozst.checkpoint");
          const bytes = readFileSync(path);
          bytes[60] = bytes[60] ^ 0xff;
          writeFileSync(path, bytes);
        },
        corruptConfig,
      ),
    );
    corruption.push(
      expectRejected(
        "header_magic_flip",
        storeDir,
        (dir) => {
          const path = join(dir, "transcript.ozst");
          const bytes = readFileSync(path);
          bytes[0] = 0x58;
          writeFileSync(path, bytes);
        },
        corruptConfig,
      ),
    );
    corruption.push(
      expectRejected(
        "truncated_tail",
        storeDir,
        (dir) => {
          const path = join(dir, "transcript.ozst");
          const bytes = readFileSync(path);
          writeFileSync(path, bytes.subarray(0, bytes.length - 50));
        },
        corruptConfig,
      ),
    );
    corruption.push(
      expectRejected(
        "corrupt_sidecar_json",
        storeDir,
        (dir) => {
          writeFileSync(join(dir, "transcript.ozst.index.json"), "{corrupt", "utf8");
        },
        corruptConfig,
      ),
    );
    corruption.push(
      expectRejected(
        "missing_sidecar",
        storeDir,
        (dir) => {
          rmSync(join(dir, "transcript.ozst.index.json"), { force: true });
        },
        corruptConfig,
      ),
    );
    const allCorruptRejected = corruption.every((item) => item.rejected && !item.opened);
    if (!allCorruptRejected) {
      throw new Error(`corruption rejection failed: ${JSON.stringify(corruption)}`);
    }

    const cacheStats = host.cacheStats();
    const disk = host.diskStats();
    output = {
      schema: "ozma.claude_bench.acquire.integration.resume/1",
      mode: "verify",
      runtime,
      runtime_version: runtimeVersion,
      pid: process.pid,
      session,
      workload: expected.workload,
      lazy_reopen: lazyReopen,
      turn_count: host.turnCount,
      total_lines: host.totalLines,
      sweep: {
        ...sweep,
        wall_ms: sweepWallMs,
        expected_digest: expected.sweep_digest,
        reference_digest: reference.digest,
        matches_expected: sweepMatchesExpected,
      },
      reference_elapsed_ms: round(reference.elapsedMs, 3),
      final_response: {
        ...finalResponse,
        expected_sha256: expected.final_response_sha256,
        matches_expected: finalMatchesExpected,
      },
      first_turn_ok: firstTurnOk,
      marker_audit: markerAudit,
      corruption: {
        all_rejected: allCorruptRejected,
        checks: corruption,
      },
      memory: sampleMemory(),
      cache: cacheStats,
      disk,
      original_files: originalFiles,
    };
  } finally {
    host.close();
  }
  writeFileSync(outputPath, `${JSON.stringify(output, null, 2)}\n`);
  console.log(
    `resume verify (${runtime}) session=${session}: lazy=${output.lazy_reopen.lazy} ` +
      `steps=${output.sweep.viewport_count} digest=${output.sweep.digest.slice(0, 16)} ` +
      `markers=${output.marker_audit.records_verified} corrupt_rejected=${output.corruption.all_rejected}`,
  );
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const mode = args.mode ?? "verify";
  const storeDir = args["store-dir"];
  const expectedPath = args.expected;
  const outputPath = args.output;
  if (!storeDir || !expectedPath || !outputPath) {
    throw new Error("--store-dir, --expected and --output are required");
  }
  const isBun = typeof globalThis.Bun !== "undefined";
  const runtime = isBun ? "bun" : "node";
  const runtimeVersion = isBun ? globalThis.Bun.version : process.version;
  if (mode === "create") {
    const session = typeof args.session === "string" ? args.session : "resume_check";
    const turns = Number(args.turns ?? 650);
    const lines = Number(args.lines ?? 1000);
    const rows = Number(args.rows ?? 40);
    const cols = Number(args.cols ?? 120);
    await createMode({
      storeDir,
      expectedPath,
      outputPath,
      session,
      turns,
      lines,
      rows,
      cols,
      tabWidth: 8,
    });
  } else if (mode === "verify") {
    verifyMode({
      storeDir,
      expectedPath,
      outputPath,
      runtime,
      runtimeVersion,
    });
  } else {
    throw new Error("--mode must be create or verify");
  }
}

main().catch((error) => {
  console.error(error && error.stack ? error.stack : String(error));
  process.exit(1);
});
