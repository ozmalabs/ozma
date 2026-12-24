"use strict";

/*
 * Owned opt-in CommonJS heap profiling hook for the J12 live-terminal study.
 *
 * Loaded only when the runner explicitly passes `--require heap_hook.cjs`.
 * The hook is inert unless J12_HEAP_PROFILE=1 and J12_CONTROL_DIR are set.
 *
 * Process selection:
 *   - The original npm-loader.js launcher process records its PID and never
 *     receives snapshots.
 *   - The terminal child spawned by index.js via process.execPath
 *     (COPILOT_RUN_APP=1, direct child of the recorded loader PID) arms a
 *     SIGUSR2 handler. No inspector/debugging port is opened.
 *
 * Boundaries are parent-triggered through a private trigger file at a
 * controlled turn boundary. Only aggregate heap statistics and raw V8
 * snapshots are written to the private control directory; the raw snapshot is
 * removed by the parent after Rust parsing and is never copied into a report.
 */

const fs = require("node:fs");
const path = require("node:path");
const v8 = require("node:v8");

function enabled() {
  return process.env.J12_HEAP_PROFILE === "1" &&
    typeof process.env.J12_CONTROL_DIR === "string" &&
    process.env.J12_CONTROL_DIR.length > 0;
}

function controlDir() {
  return process.env.J12_CONTROL_DIR;
}

function ensurePrivateDir(dir) {
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  try {
    fs.chmodSync(dir, 0o700);
  } catch {}
}

function writeAtomicJson(target, value) {
  const tmp = target + ".tmp." + process.pid + "." + Math.random().toString(36).slice(2);
  fs.writeFileSync(tmp, JSON.stringify(value, null, 2) + "\n", {
    encoding: "utf8",
    mode: 0o600,
    flag: "wx",
  });
  fs.renameSync(tmp, target);
  try {
    fs.chmodSync(target, 0o600);
  } catch {}
}

function readJsonIfPresent(target) {
  try {
    return JSON.parse(fs.readFileSync(target, "utf8"));
  } catch {
    return null;
  }
}

function safeBasename(value) {
  if (typeof value !== "string" || value.length === 0) return null;
  return path.basename(value);
}

function scriptBasename() {
  return safeBasename(process.argv[1]);
}

function identity(role, armed) {
  const execArgv = Array.isArray(process.execArgv) ? process.execArgv : [];
  return {
    role,
    armed,
    pid: process.pid,
    ppid: process.ppid,
    exec_basename: safeBasename(process.execPath),
    script_basename: scriptBasename(),
    node_version: process.version,
    run_app_env: process.env.COPILOT_RUN_APP === "1",
    loader_pid_env_matches_ppid:
      Number(process.env.COPILOT_LOADER_PID) === process.ppid,
    require_flag_count: execArgv.filter((arg) => arg === "--require" || arg === "-r").length,
    inspector_flag_present: execArgv.some(
      (arg) => typeof arg === "string" &&
        (arg === "--inspect" || arg === "--inspect-brk" || arg.startsWith("--inspect=") ||
          arg.startsWith("--inspect-brk=") || arg === "--debug" || arg.startsWith("--debug="))
    ),
  };
}

function positiveIntEnv(name, fallback) {
  const parsed = Number(process.env[name]);
  return Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : fallback;
}

function runProfileBoundary(turn) {
  const control = controlDir();
  const snapshots = path.join(control, "snapshots");
  ensurePrivateDir(snapshots);
  const snapshotPath = path.join(snapshots, `snap_turn_${turn}.heapsnapshot`);
  const statsPath = path.join(control, `stats_turn_${turn}.json`);
  const donePath = path.join(control, `done_turn_${turn}.json`);

  if (fs.existsSync(snapshotPath) || fs.existsSync(donePath)) {
    writeAtomicJson(donePath, {
      schema: 1,
      turn,
      pid: process.pid,
      ok: false,
      error_code: "duplicate_boundary",
    });
    return;
  }

  const maxHeapBytes = positiveIntEnv("J12_MAX_HEAP_BYTES", 2 * 1024 * 1024 * 1024);
  const maxRssBytes = positiveIntEnv("J12_MAX_RSS_BYTES", 3 * 1024 * 1024 * 1024);
  const before = v8.getHeapStatistics();
  const beforeUsage = process.memoryUsage();
  const base = {
    schema: 1,
    turn,
    pid: process.pid,
    ppid: process.ppid,
    profile_host: "embedded ozma-js terminal child",
    before: {
      used_heap_size: before.used_heap_size,
      total_heap_size: before.total_heap_size,
      total_heap_size_executable: before.total_heap_size_executable,
      total_physical_size: before.total_physical_size,
      total_available_size: before.total_available_size,
      heap_size_limit: before.heap_size_limit,
      malloced_memory: before.malloced_memory,
      peak_malloced_memory: before.peak_malloced_memory,
      external_memory: before.external_memory,
      number_of_native_contexts: before.number_of_native_contexts,
      number_of_detached_contexts: before.number_of_detached_contexts,
      total_global_handles_size: before.total_global_handles_size,
      used_global_handles_size: before.used_global_handles_size,
      rss: beforeUsage.rss,
      array_buffers: beforeUsage.arrayBuffers,
      external: beforeUsage.external,
      heap_used: beforeUsage.heapUsed,
    },
    guard: {
      max_heap_bytes: maxHeapBytes,
      max_rss_bytes: maxRssBytes,
    },
  };

  if (before.used_heap_size > maxHeapBytes || beforeUsage.rss > maxRssBytes) {
    const record = {
      ...base,
      ok: false,
      error_code: "memory_guard_aborted",
      guard_triggered: true,
      get_heap_statistics_called: true,
      write_heap_snapshot_called: false,
    };
    writeAtomicJson(statsPath, record);
    writeAtomicJson(donePath, {
      schema: 1,
      turn,
      pid: process.pid,
      ok: false,
      error_code: "memory_guard_aborted",
      stats_file: `stats_turn_${turn}.json`,
    });
    return;
  }

  let snapshotWritten = false;
  let errorCode = null;
  let after = null;
  let afterUsage = null;
  const started = process.hrtime.bigint();
  try {
    v8.writeHeapSnapshot(snapshotPath);
    snapshotWritten = true;
    try {
      fs.chmodSync(snapshotPath, 0o600);
    } catch {}
  } catch (error) {
    errorCode = typeof error === "object" && error && typeof error.code === "string"
      ? error.code
      : "snapshot_write_failed";
    try {
      fs.unlinkSync(snapshotPath);
    } catch {}
  }
  const elapsedNs = process.hrtime.bigint() - started;
  after = v8.getHeapStatistics();
  afterUsage = process.memoryUsage();

  let snapshotBytes = null;
  try {
    snapshotBytes = fs.statSync(snapshotPath).size;
  } catch {}
  const maxSnapshotBytes = positiveIntEnv("J12_MAX_SNAPSHOT_BYTES", 2 * 1024 * 1024 * 1024);
  if (snapshotWritten && snapshotBytes !== null && snapshotBytes > maxSnapshotBytes) {
    try {
      fs.unlinkSync(snapshotPath);
    } catch {}
    snapshotWritten = false;
    errorCode = "snapshot_size_guard";
  }

  const record = {
    ...base,
    ok: snapshotWritten && errorCode === null,
    error_code: errorCode,
    guard_triggered: false,
    snapshot_bytes: snapshotWritten ? snapshotBytes : null,
    snapshot_file: snapshotWritten ? `snap_turn_${turn}.heapsnapshot` : null,
    write_elapsed_ms: Number(elapsedNs / 1000000n),
    after: {
      used_heap_size: after.used_heap_size,
      total_heap_size: after.total_heap_size,
      total_physical_size: after.total_physical_size,
      heap_size_limit: after.heap_size_limit,
      malloced_memory: after.malloced_memory,
      external_memory: after.external_memory,
      number_of_native_contexts: after.number_of_native_contexts,
      number_of_detached_contexts: after.number_of_detached_contexts,
      rss: afterUsage.rss,
      array_buffers: afterUsage.arrayBuffers,
      external: afterUsage.external,
      heap_used: afterUsage.heapUsed,
    },
    get_heap_statistics_called: true,
    write_heap_snapshot_called: snapshotWritten || errorCode !== "snapshot_write_failed",
  };
  writeAtomicJson(statsPath, record);
  writeAtomicJson(donePath, {
    schema: 1,
    turn,
    pid: process.pid,
    ok: record.ok,
    error_code: errorCode,
    stats_file: `stats_turn_${turn}.json`,
    snapshot_file: record.snapshot_file,
  });
}

if (enabled()) {
  try {
    const control = controlDir();
    ensurePrivateDir(control);
    const script = scriptBasename();
    const execBase = safeBasename(process.execPath);

    if (script === "npm-loader.js" && execBase === "ozma-js") {
      const loaderIdentity = identity("launcher", false);
      writeAtomicJson(path.join(control, "loader_identity.json"), loaderIdentity);
      try {
        writeAtomicJson(path.join(control, "loader.pid.json"), { pid: process.pid });
      } catch {}
    } else if (
      script === "index.js" &&
      execBase === "ozma-js" &&
      process.env.COPILOT_RUN_APP === "1"
    ) {
      const loaderFile = readJsonIfPresent(path.join(control, "loader.pid.json"));
      const loaderPid = loaderFile && Number.isInteger(loaderFile.pid) ? loaderFile.pid : null;
      if (loaderPid !== null && process.ppid === loaderPid) {
        let armed = false;
        if (!runProfileBoundary._armed) {
          process.on("SIGUSR2", () => {
            try {
              const trigger = readJsonIfPresent(path.join(control, "trigger.json"));
              const turn = trigger && Number.isInteger(trigger.turn) ? trigger.turn : null;
              if (turn === null || turn < 0 || turn > 1000000) {
                writeAtomicJson(path.join(control, "trigger_error.json"), {
                  schema: 1,
                  pid: process.pid,
                  ok: false,
                  error_code: "invalid_trigger",
                });
                return;
              }
              runProfileBoundary(turn);
            } catch (error) {
              try {
                writeAtomicJson(path.join(control, "trigger_error.json"), {
                  schema: 1,
                  pid: process.pid,
                  ok: false,
                  error_code: typeof error === "object" && error && typeof error.code === "string"
                    ? error.code
                    : "handler_failed",
                });
              } catch {}
            }
          });
          runProfileBoundary._armed = true;
          armed = true;
        }
        writeAtomicJson(
          path.join(control, "target_identity.json"),
          identity("terminal_child", armed)
        );
      }
    }
  } catch {}
}
