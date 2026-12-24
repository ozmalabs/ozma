"use strict";

/*
 * Owned, opt-in preload for the J12 allocator-trim diagnostic.
 *
 * Loaded only by trim_diagnostic.py with:
 *   ozma-js --expose-gc --require trim_probe.cjs npm-loader.js ...
 *
 * Inert unless OZMA_J12_TRIM_PROBE=1 and OZMA_J12_TRIM_DIR point to a private
 * disposable control directory. It also requires the sibling opt-in addon
 * ozma_trim.node (loaded only here). Normal application use never loads this
 * preload or addon.
 *
 * Roles:
 *   parent: original npm-loader.js process; answers memory/allocator sample
 *           requests; never watches or applies any trigger/action.
 *   app:    terminal child (COPILOT_RUN_APP=1, entry basename index.js,
 *           executable basename ozma-js, main thread); answers samples and,
 *           only on trigger.json, applies exactly one requested idle action:
 *             trim           -> one addon malloc_trim(0), no GC
 *             gc_then_trim   -> one global.gc() then one malloc_trim(0)
 *           The trigger is one-off. No action runs automatically at load or
 *           exit; an exit handler writes final status only.
 *
 * Only fixed identity fields, nonnegative numeric counts, mallinfo2 snapshots
 * and booleans are stored; no paths, bodies or credentials are included.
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
    process.env.OZMA_J12_TRIM_PROBE === "1" &&
    typeof process.env.OZMA_J12_TRIM_DIR === "string" &&
    process.env.OZMA_J12_TRIM_DIR.length > 0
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
  const dir = process.env.OZMA_J12_TRIM_DIR;
  const pollMs = 25;
  let requestCounter = 0;
  let lastRequestId = null;
  let gcInvokedCount = 0;
  let trimInvokedCount = 0;
  let triggerApplied = false;
  let triggerAction = null;
  let triggerError = null;
  let triggerGcMethod = null;
  let triggerGcCallMs = null;
  let triggerTrimCallMs = null;
  let triggerTrimReturnCode = null;
  let triggerBefore = null;
  let triggerAfterGc = null;
  let triggerAfterTrim = null;
  let triggerAfterAction = null;
  let addonLoaded = false;
  let addonError = null;
  let addonInfo = null;
  let addon = null;

  try {
    const addonPath = path.join(__dirname, "ozma_trim.node");
    const moduleObject = { exports: {} };
    process.dlopen(moduleObject, addonPath);
    addon = moduleObject.exports;
    if (
      addon &&
      typeof addon.glibcInfo === "function" &&
      typeof addon.mallinfo2 === "function" &&
      typeof addon.malloc_trim === "function"
    ) {
      const info = addon.glibcInfo();
      if (info && typeof info === "object") {
        addonInfo = {
          glibc_version: info.glibc_version,
          glibc_available: info.glibc_available,
          malloc_trim_available: info.malloc_trim_available,
          mallinfo2_available: info.mallinfo2_available,
          automatic_action: info.automatic_action,
          mallinfo2_size_bytes: info.mallinfo2_size_bytes,
          size_t_bytes: info.size_t_bytes,
          napi_module_version: info.napi_module_version,
        };
        addonLoaded = true;
      }
    } else {
      addonError = "missing_exports";
    }
  } catch (error) {
    addonError =
      error && typeof error.code === "string"
        ? error.code
        : error && typeof error.name === "string"
          ? error.name
          : "addon_load_failed";
  }

  const MALLINFO_KEYS = [
    "arena",
    "ordblks",
    "smblks",
    "hblks",
    "hblkhd",
    "usmblks",
    "fsmblks",
    "uordblks",
    "fordblks",
    "keepcost",
  ];

  function snapshotAllocator() {
    if (!addonLoaded || !addon) return null;
    try {
      const raw = addon.mallinfo2();
      if (!raw || typeof raw !== "object") return null;
      const output = {};
      for (const key of MALLINFO_KEYS) {
        const value = raw[key];
        if (!Number.isFinite(value) || value < 0) return null;
        output[key] = Math.round(value);
      }
      return output;
    } catch {
      return null;
    }
  }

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
      addon_loaded: addonLoaded,
      addon_error: addonError,
      addon_info: addonInfo,
      pid: process.pid,
      ppid: process.ppid,
      gc_invoked_count: gcInvokedCount,
      trim_invoked_count: trimInvokedCount,
      trigger_applied: triggerApplied,
      trigger_action: triggerAction,
      trigger_error: triggerError,
      trigger_gc_method: triggerGcMethod,
      trigger_gc_call_ms: triggerGcCallMs,
      trigger_trim_call_ms: triggerTrimCallMs,
      trigger_trim_return_code: triggerTrimReturnCode,
      trigger_mallinfo2_before: triggerBefore,
      trigger_mallinfo2_after_gc: triggerAfterGc,
      trigger_mallinfo2_after_trim: triggerAfterTrim,
      trigger_mallinfo2_after_action: triggerAfterAction,
      mallinfo2: snapshotAllocator(),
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

  function readJson(file) {
    try {
      return JSON.parse(fs.readFileSync(file, "utf8"));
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
    if (!trigger || typeof trigger !== "object") return;
    const action = trigger.action;
    if (action !== "trim" && action !== "gc_then_trim") {
      triggerApplied = true;
      triggerAction = typeof action === "string" ? action.slice(0, 32) : null;
      triggerError = "unsupported_action";
      try {
        atomicWrite("trigger_result.json", {
          schema: 1,
          ...stats(),
          action: action,
          applied: false,
        });
      } catch {}
      return;
    }
    const pad =
      Number.isInteger(trigger.pad) && trigger.pad >= 0 && trigger.pad < 1024
        ? trigger.pad
        : 0;
    triggerApplied = true;
    triggerAction = action;
    triggerBefore = snapshotAllocator();
    let failed = false;
    if (action === "gc_then_trim") {
      const started = process.hrtime.bigint();
      try {
        if (typeof global.gc !== "function") {
          triggerError = "gc_unavailable";
          failed = true;
        } else {
          global.gc();
          triggerGcMethod = "global.gc";
          gcInvokedCount += 1;
        }
      } catch (error) {
        triggerError =
          error && typeof error.name === "string" ? error.name : "gc_failed";
        failed = true;
      }
      const elapsedNs = process.hrtime.bigint() - started;
      triggerGcCallMs = Number(elapsedNs) / 1e6;
      triggerAfterGc = snapshotAllocator();
    }
    if (!addonLoaded || !addon) {
      triggerError = triggerError || addonError || "addon_unavailable";
      failed = true;
    } else {
      const started = process.hrtime.bigint();
      try {
        const code = addon.malloc_trim(pad);
        trimInvokedCount += 1;
        triggerTrimReturnCode = Number.isInteger(code) ? code : Math.round(code);
        if (triggerTrimReturnCode < 0) {
          triggerError = "trim_negative_return";
          failed = true;
        }
      } catch (error) {
        triggerError =
          error && typeof error.name === "string" ? error.name : "trim_failed";
        failed = true;
      }
      const elapsedNs = process.hrtime.bigint() - started;
      triggerTrimCallMs = Number(elapsedNs) / 1e6;
      triggerAfterTrim = snapshotAllocator();
    }
    triggerAfterAction = snapshotAllocator();
    const applied =
      !failed &&
      triggerError === null &&
      trimInvokedCount === 1 &&
      (action === "trim" || gcInvokedCount === 1);
    try {
      atomicWrite("trigger_result.json", {
        schema: 1,
        action: action,
        pad: pad,
        applied: applied,
        role: role,
        app_isolate: role === "app",
        main_thread: isMainThread,
        run_app_env: process.env.COPILOT_RUN_APP === "1",
        script_basename: safeBasename(process.argv[1]),
        exec_basename: safeBasename(process.execPath),
        addon_loaded: addonLoaded,
        addon_error: addonError,
        addon_info: addonInfo,
        gc_invoked_count: gcInvokedCount,
        trim_invoked_count: trimInvokedCount,
        trigger_error: triggerError,
        trigger_gc_method: triggerGcMethod,
        trigger_gc_call_ms: triggerGcCallMs,
        trigger_trim_call_ms: triggerTrimCallMs,
        trigger_trim_return_code: triggerTrimReturnCode,
        mallinfo2_before: triggerBefore,
        mallinfo2_after_gc: triggerAfterGc,
        mallinfo2_after_trim: triggerAfterTrim,
        mallinfo2_after_action: triggerAfterAction,
        request_counter_at_trigger: requestCounter,
      });
    } catch {}
  }

  try {
    atomicWrite("identity_" + role + ".json", {
      schema: 1,
      ...stats(),
      poll_interval_ms: pollMs,
    });
  } catch {}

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
