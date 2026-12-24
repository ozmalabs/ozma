"use strict";

/*
 * Owned, opt-in preload for the J12 pre-exit idle-GC diagnostic.
 *
 * Loaded only by idle_diagnostic.py with:
 *   ozma-js --expose-gc --require idle_probe.cjs npm-loader.js ...
 *
 * Inert unless OZMA_J12_IDLE_PROBE=1 and OZMA_J12_IDLE_DIR point to a private
 * disposable control directory. It does not modify the application.
 *
 * Two roles can arm in one trial, using only private files in that disposable
 * directory (no sockets, inspector or ambient state):
 *   parent: original npm-loader.js process; answers memory sample requests;
 *           never watches or applies the trigger.
 *   app:    terminal child (COPILOT_RUN_APP=1, entry basename index.js,
 *           executable basename ozma-js, main thread); answers sample requests
 *           and, only when trigger.json appears with {"action":"gc"}, invokes
 *           one explicit global.gc() from --expose-gc. The trigger is one-off.
 *
 * There is no exit GC handler. One final status file is written at exit
 * without forcing GC so the harness can verify the app isolate was not
 * collected at shutdown. Responses contain only fixed identity booleans,
 * numeric memory fields and trigger status; no paths, bodies or credentials.
 */

const fs = require("node:fs");
const v8 = require("node:v8");
const { isMainThread } = require("node:worker_threads");

function safeBasename(value) {
  if (typeof value !== "string" || value.length === 0) return null;
  const slash = Math.max(value.lastIndexOf("/"), value.lastIndexOf("\\"));
  return slash >= 0 ? value.slice(slash + 1) : value;
}

function enabled() {
  return (
    process.env.OZMA_J12_IDLE_PROBE === "1" &&
    typeof process.env.OZMA_J12_IDLE_DIR === "string" &&
    process.env.OZMA_J12_IDLE_DIR.length > 0
  );
}

function roleForProcess() {
  if (!isMainThread) return null;
  const execBase = safeBasename(process.execPath);
  const script = safeBasename(process.argv[1]);
  if (execBase !== "ozma-js") return null;
  if (process.env.COPILOT_RUN_APP === "1" && script === "index.js") {
    return "app";
  }
  if (
    process.env.COPILOT_RUN_APP !== "1" &&
    (script === "npm-loader.js" || script === "index.js")
  ) {
    return "parent";
  }
  return null;
}

function rounded(value) {
  return Number.isFinite(value) ? Math.round(value) : 0;
}

const role = enabled() ? roleForProcess() : null;

if (role !== null) {
  const dir = process.env.OZMA_J12_IDLE_DIR;
  const pollMs = 25;
  let requestCounter = 0;
  let lastRequestId = null;
  let gcInvokedCount = 0;
  let triggerApplied = false;
  let triggerError = null;
  let triggerGcMethod = null;
  let triggerGcCallMs = null;
  let triggerSeenAtRequestCount = null;

  function atomicWrite(name, value) {
    const target = dir + "/" + name;
    const temp = target + ".tmp." + process.pid;
    fs.writeFileSync(temp, JSON.stringify(value) + "\n", {
      encoding: "utf8",
      mode: 0o600,
      flag: "w",
    });
    fs.renameSync(temp, target);
  }

  function stats() {
    const heap = v8.getHeapStatistics();
    const usage = process.memoryUsage();
    return {
      role: role,
      app_isolate: role === "app",
      main_thread: isMainThread,
      run_app_env: process.env.COPILOT_RUN_APP === "1",
      script_basename: safeBasename(process.argv[1]),
      exec_basename: safeBasename(process.execPath),
      expose_gc_available: typeof global.gc === "function",
      pid: process.pid,
      ppid: process.ppid,
      gc_invoked_count: gcInvokedCount,
      trigger_applied: triggerApplied,
      trigger_error: triggerError,
      trigger_gc_method: triggerGcMethod,
      trigger_gc_call_ms: triggerGcCallMs,
      trigger_seen_after_requests: triggerSeenAtRequestCount,
      heap_used_bytes: rounded(usage.heapUsed),
      heap_committed_bytes: rounded(usage.heapTotal),
      external_bytes: rounded(usage.external),
      array_buffers_bytes: rounded(usage.arrayBuffers),
      rss_bytes: rounded(usage.rss),
      v8_total_heap_size_bytes: rounded(heap.total_heap_size),
      v8_total_physical_size_bytes: rounded(heap.total_physical_size),
      v8_heap_size_limit_bytes: rounded(heap.heap_size_limit),
      v8_used_heap_size_bytes: rounded(heap.used_heap_size),
      v8_external_memory_bytes: rounded(heap.external_memory),
      v8_malloced_memory_bytes: rounded(heap.malloced_memory),
    };
  }

  function readJson(path) {
    try {
      return JSON.parse(fs.readFileSync(path, "utf8"));
    } catch {
      return null;
    }
  }

  function handleSample() {
    const request = readJson(dir + "/request_" + role + ".json");
    if (!request || typeof request !== "object") return;
    const id = request.request_id;
    if (!Number.isInteger(id) || id === lastRequestId) return;
    lastRequestId = id;
    requestCounter += 1;
    try {
      atomicWrite("response_" + role + ".json", {
        schema: 1,
        request_id: id,
        ...stats(),
      });
    } catch {
      // Keep app behavior authoritative if the disposable file disappears.
    }
  }

  function handleTrigger() {
    if (role !== "app" || triggerApplied) return;
    let trigger = null;
    try {
      if (!fs.existsSync(dir + "/trigger.json")) return;
      trigger = readJson(dir + "/trigger.json");
    } catch {
      return;
    }
    if (!trigger || trigger.action !== "gc") return;
    triggerApplied = true;
    triggerSeenAtRequestCount = requestCounter;
    const started = process.hrtime.bigint();
    let errorName = null;
    let method = null;
    try {
      if (typeof global.gc !== "function") {
        errorName = "gc_unavailable";
      } else {
        global.gc();
        method = "global.gc";
        gcInvokedCount += 1;
      }
    } catch (error) {
      errorName =
        error && typeof error.name === "string" ? error.name : "gc_failed";
    }
    const elapsedNs = process.hrtime.bigint() - started;
    triggerError = errorName;
    triggerGcMethod = method;
    triggerGcCallMs = Number(elapsedNs) / 1e6;
    try {
      atomicWrite("trigger_result.json", {
        schema: 1,
        role: role,
        app_isolate: role === "app",
        main_thread: isMainThread,
        run_app_env: process.env.COPILOT_RUN_APP === "1",
        script_basename: safeBasename(process.argv[1]),
        exec_basename: safeBasename(process.execPath),
        action: "gc",
        applied: errorName === null && gcInvokedCount === 1,
        gc_method: method,
        gc_error: errorName,
        gc_invoked_count: gcInvokedCount,
        gc_call_ms: triggerGcCallMs,
        request_counter_at_trigger: requestCounter,
      });
    } catch {
      // Ignore private write failure.
    }
  }

  try {
    atomicWrite("identity_" + role + ".json", {
      schema: 1,
      ...stats(),
      poll_interval_ms: pollMs,
    });
  } catch {
    // If the private control directory is not usable, stay inert.
  }

  const timer = setInterval(() => {
    handleSample();
    handleTrigger();
  }, pollMs);
  if (typeof timer.unref === "function") timer.unref();

  process.on("exit", () => {
    try {
      atomicWrite("final_" + role + ".json", {
        schema: 1,
        ...stats(),
        request_counter: requestCounter,
      });
    } catch {}
  });
}
