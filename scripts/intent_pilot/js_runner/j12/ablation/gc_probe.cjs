"use strict";

/*
 * Owned, opt-in, end-of-trial diagnostic GC probe for the J12 ablation.
 *
 * Loaded only when the runner explicitly passes:
 *   ozma-js --expose-gc --require gc_probe.cjs npm-loader.js ...
 *
 * It is inert unless:
 *   - OZMA_J12_GC_PROBE === "1" and OZMA_J12_GC_FILE is set;
 *   - this is the main thread of the terminal application child:
 *     COPILOT_RUN_APP === "1", entry basename "index.js",
 *     executable basename "ozma-js".
 *
 * The loader/parent process is inert and never writes. In the application
 * child, one process "exit" listener runs after the terminal trial has ended
 * (after /exit) and calls one explicit full GC: global.gc() from --expose-gc,
 * with v8.queryObjects(Object) only as a supported fallback when global.gc is
 * unavailable. It never requests a GC during the timed conversation turns.
 * Only aggregate numeric statistics and fixed booleans are written; no paths,
 * request bodies, replies or credentials are included.
 */

const fs = require("node:fs");
const path = require("node:path");
const v8 = require("node:v8");
const { isMainThread } = require("node:worker_threads");

function safeBasename(value) {
  if (typeof value !== "string" || value.length === 0) return null;
  const slash = Math.max(value.lastIndexOf("/"), value.lastIndexOf("\\"));
  return slash >= 0 ? value.slice(slash + 1) : value;
}

function enabled() {
  return (
    process.env.OZMA_J12_GC_PROBE === "1" &&
    typeof process.env.OZMA_J12_GC_FILE === "string" &&
    process.env.OZMA_J12_GC_FILE.length > 0
  );
}

function isAppIsolate() {
  return (
    isMainThread === true &&
    process.env.COPILOT_RUN_APP === "1" &&
    safeBasename(process.argv[1]) === "index.js" &&
    safeBasename(process.execPath) === "ozma-js"
  );
}

function numberOrZero(value) {
  return Number.isFinite(value) ? Math.round(value) : 0;
}

function heapSnapshot() {
  const heap = v8.getHeapStatistics();
  const usage = process.memoryUsage();
  return {
    used_heap_size: numberOrZero(heap.used_heap_size),
    total_heap_size: numberOrZero(heap.total_heap_size),
    total_physical_size: numberOrZero(heap.total_physical_size),
    total_available_size: numberOrZero(heap.total_available_size),
    heap_size_limit: numberOrZero(heap.heap_size_limit),
    malloced_memory: numberOrZero(heap.malloced_memory),
    peak_malloced_memory: numberOrZero(heap.peak_malloced_memory),
    external_memory: numberOrZero(heap.external_memory),
    number_of_native_contexts: numberOrZero(heap.number_of_native_contexts),
    number_of_detached_contexts: numberOrZero(heap.number_of_detached_contexts),
    rss: numberOrZero(usage.rss),
    heap_used: numberOrZero(usage.heapUsed),
    heap_total: numberOrZero(usage.heapTotal),
    external: numberOrZero(usage.external),
    array_buffers: numberOrZero(usage.arrayBuffers),
  };
}

function writePayload(payload) {
  const target = process.env.OZMA_J12_GC_FILE;
  const text = JSON.stringify(payload) + "\n";
  fs.writeFileSync(target, text, { encoding: "utf8", mode: 0o600, flag: "w" });
  try {
    fs.chmodSync(target, 0o600);
  } catch {}
}

if (enabled() && isAppIsolate() && !global.__ozmaJ12GcProbeArmed) {
  Object.defineProperty(global, "__ozmaJ12GcProbeArmed", {
    value: true,
    enumerable: false,
    configurable: false,
    writable: false,
  });

  process.on("exit", () => {
    const before = heapSnapshot();
    let method = null;
    let errorName = null;
    let gcInvoked = 0;
    const started = process.hrtime.bigint();
    try {
      if (typeof global.gc === "function") {
        global.gc();
        method = "global.gc";
        gcInvoked = 1;
      } else if (v8 && typeof v8.queryObjects === "function") {
        // Supported Node fallback: queryObjects triggers a full GC before
        // counting. Not used when --expose-gc provided global.gc above.
        v8.queryObjects(Object);
        method = "v8.queryObjects";
        gcInvoked = 1;
      } else {
        errorName = "gc_unavailable";
      }
    } catch (error) {
      errorName =
        error && typeof error.name === "string" ? error.name : "gc_failed";
    }
    const elapsedNs = process.hrtime.bigint() - started;
    const after = heapSnapshot();
    const payload = {
      schema: 1,
      app_isolate: true,
      main_thread: true,
      run_app_env: true,
      script_basename: "index.js",
      exec_basename: "ozma-js",
      gc_method: method,
      gc_invoked_count: gcInvoked,
      gc_error: errorName,
      gc_elapsed_ms: Number(elapsedNs) / 1e6,
      before: before,
      after: after,
      reclaimed_used_heap_bytes: before.used_heap_size - after.used_heap_size,
      reclaimed_rss_bytes: before.rss - after.rss,
      retained_used_heap_bytes: after.used_heap_size,
    };
    try {
      writePayload(payload);
    } catch {
      // Never alter application exit behavior if the private file cannot be
      // written (for example a failed/timed-out trial with cleanup underway).
    }
  });
}
