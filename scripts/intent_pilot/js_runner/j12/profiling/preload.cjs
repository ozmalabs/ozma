'use strict';

/*
 * J12 opt-in profiling preload for the actual embedded-Node application child.
 *
 * Inert unless J12_PROFILE_OPT_IN=1 and J12_PROBE_OUT are present in the
 * environment. It uses only local in-process Node APIs:
 *   - perf_hooks PerformanceObserver('gc') (natural GC, never forces GC)
 *   - v8 heap statistics / heap-space statistics
 *   - process.memoryUsage() external and array-buffer memory
 *   - perf_hooks monitorEventLoopDelay
 *   - node:inspector Session.connect() CPU profiler (no network debugger)
 *
 * Raw CPU profiles are reduced to fixed categories, builtin/API family labels
 * and numeric source positions immediately; no raw profile, heap snapshot,
 * script text, filesystem path or prompt text is written. The output file is a
 * private temporary aggregate consumed and deleted by run_profile.py.
 */

(function main() {
  if (process.env.J12_PROFILE_OPT_IN !== '1') return;

  let isMainThread = true;
  try {
    isMainThread = require('node:worker_threads').isMainThread !== false;
  } catch {
    isMainThread = true;
  }
  if (!isMainThread) return;

  const fs = require('node:fs');
  const crypto = require('node:crypto');
  const v8 = require('node:v8');
  const path = require('node:path');
  const { pathToFileURL } = require('node:url');
  const {
    PerformanceObserver,
    monitorEventLoopDelay,
    constants: perfHooksConstants,
  } = require('node:perf_hooks');
  const inspector = require('node:inspector');

  // Each instrumented process (launcher and actual application child) writes
  // its own private aggregate file named by pid; files are deleted by runner.
  let outPath = process.env.J12_PROBE_OUT || null;
  if (process.env.J12_PROBE_DIR) {
    outPath = path.join(process.env.J12_PROBE_DIR, 'probe-' + String(process.pid) + '.json');
  }
  if (!outPath) return;

  const errors = [];
  function noteError(kind, err) {
    // Never retain error messages or stacks: they can include paths/source text.
    let name = 'Error';
    try {
      if (err && typeof err.name === 'string' && /^[A-Za-z0-9_]{1,40}$/.test(err.name)) {
        name = err.name;
      }
    } catch {}
    if (errors.length < 32) errors.push({ kind: String(kind), error_name: name });
  }

  function sha256Buffer(buf) {
    try {
      return crypto.createHash('sha256').update(buf).digest('hex');
    } catch {
      return null;
    }
  }

  function sha256File(pathValue) {
    try {
      return sha256Buffer(fs.readFileSync(pathValue));
    } catch {
      return null;
    }
  }

  function finiteNumber(value, digits) {
    if (typeof value !== 'number' || !Number.isFinite(value)) return null;
    const factor = Math.pow(10, digits == null ? 3 : digits);
    return Math.round(value * factor) / factor;
  }

  function intNumber(value) {
    if (typeof value !== 'number' || !Number.isFinite(value)) return null;
    return Math.trunc(value);
  }

  function safeSpaceName(name) {
    if (typeof name === 'string' && /^[a-z0-9_]{1,64}$/.test(name)) return name;
    return 'other_space';
  }

  const sampleMsRaw = Number(process.env.J12_PROBE_SAMPLE_MS);
  const segmentMsRaw = Number(process.env.J12_PROBE_SEGMENT_MS);
  const sampleMs = Number.isFinite(sampleMsRaw) && sampleMsRaw >= 20 ? Math.min(sampleMsRaw, 5000) : 200;
  const segmentMs = Number.isFinite(segmentMsRaw) && segmentMsRaw >= 50 ? Math.min(segmentMsRaw, 10000) : 500;

  const preloadPath = __filename;
  const probeUrl = pathToFileURL(preloadPath).href;

  /* ---------- identity and process verification ---------- */

  let entryScriptSha = null;
  let entryScriptBytes = null;
  try {
    const entry = process.argv[1];
    if (typeof entry === 'string' && entry.length > 0) {
      const buf = fs.readFileSync(entry);
      entryScriptBytes = buf.length;
      entryScriptSha = sha256Buffer(buf);
    }
  } catch {
    entryScriptSha = null;
  }

  const nodeOptionsHasRequire = typeof process.env.NODE_OPTIONS === 'string' &&
    /(?:^|\s)--require(?:\s|=)/.test(process.env.NODE_OPTIONS);

  /* ---------- perf_hooks GC observer ---------- */

  // Map entry.detail.kind using the runtime perf_hooks constants, never a
  // hard-coded numeric table. Pinned embedded Node 24.22.1 values:
  // MINOR=1, MINOR_MARK_SWEEP=2, MAJOR=4, INCREMENTAL=8, WEAKCB=16.
  const gcKindConstants = {
    minor: perfHooksConstants.NODE_PERFORMANCE_GC_MINOR,
    minor_mark_sweep: perfHooksConstants.NODE_PERFORMANCE_GC_MINOR_MARK_SWEEP,
    major: perfHooksConstants.NODE_PERFORMANCE_GC_MAJOR,
    incremental: perfHooksConstants.NODE_PERFORMANCE_GC_INCREMENTAL,
    weakcb: perfHooksConstants.NODE_PERFORMANCE_GC_WEAKCB,
  };
  const gcKindNames = {};
  for (const [name, code] of Object.entries(gcKindConstants)) {
    if (typeof code === 'number' && Number.isFinite(code)) gcKindNames[code] = name;
  }
  const gcKindMap = {};
  for (const [code, name] of Object.entries(gcKindNames)) {
    gcKindMap[String(code)] = name;
  }
  const gcStats = {
    total_events: 0,
    by_kind: {
      minor: 0,
      minor_mark_sweep: 0,
      major: 0,
      incremental: 0,
      weakcb: 0,
      unknown: 0,
    },
    kind_constants: gcKindConstants,
    kind_map: gcKindMap,
    by_flags: {},
    observer_connected: false,
    forced_gc_used_by_probe: false,
  };
  let gcObserver = null;
  try {
    gcObserver = new PerformanceObserver((list) => {
      try {
        for (const entry of list.getEntries()) {
          let kind = 0;
          let flags = 0;
          try {
            if (entry && entry.detail && typeof entry.detail === 'object') {
              kind = Number(entry.detail.kind) || 0;
              flags = Number(entry.detail.flags) || 0;
            } else {
              kind = Number(entry.kind) || 0;
              flags = Number(entry.flags) || 0;
            }
          } catch {}
          gcStats.total_events += 1;
          const kindName = gcKindNames[kind] || 'unknown';
          gcStats.by_kind[kindName] = (gcStats.by_kind[kindName] || 0) + 1;
          const flagKey = String(flags);
          gcStats.by_flags[flagKey] = (gcStats.by_flags[flagKey] || 0) + 1;
        }
      } catch (err) {
        noteError('gc_observer_callback', err);
      }
    });
    gcObserver.observe({ entryTypes: ['gc'] });
    gcStats.observer_connected = true;
  } catch (err) {
    noteError('gc_observer_setup', err);
  }

  /* ---------- event loop delay ---------- */

  let eld = null;
  let eldEnabled = false;
  try {
    eld = monitorEventLoopDelay({ resolution: 20 });
    eld.enable();
    eldEnabled = true;
  } catch (err) {
    noteError('event_loop_delay_setup', err);
  }

  /* ---------- heap / external memory snapshots ---------- */

  let heapStatisticsCalls = 0;

  function memorySnapshot() {
    const snap = {
      rss_bytes: null,
      heap_total_bytes: null,
      heap_used_bytes: null,
      external_bytes: null,
      array_buffers_bytes: null,
      total_heap_size_bytes: null,
      total_physical_size_bytes: null,
      total_available_size_bytes: null,
      heap_size_limit_bytes: null,
      malloced_memory_bytes: null,
      peak_malloced_memory_bytes: null,
      external_memory_bytes: null,
      native_contexts: null,
      detached_contexts: null,
      global_handles_size_bytes: null,
      used_global_handles_size_bytes: null,
      gc_events_total: gcStats.total_events,
      spaces: {},
    };
    try {
      const m = process.memoryUsage();
      snap.rss_bytes = intNumber(m.rss);
      snap.heap_total_bytes = intNumber(m.heapTotal);
      snap.heap_used_bytes = intNumber(m.heapUsed);
      snap.external_bytes = intNumber(m.external);
      snap.array_buffers_bytes = intNumber(m.arrayBuffers);
    } catch (err) {
      noteError('memory_usage', err);
    }
    try {
      const h = v8.getHeapStatistics();
      heapStatisticsCalls += 1;
      snap.total_heap_size_bytes = intNumber(h.total_heap_size);
      snap.total_physical_size_bytes = intNumber(h.total_physical_size);
      snap.total_available_size_bytes = intNumber(h.total_available_size);
      snap.heap_size_limit_bytes = intNumber(h.heap_size_limit);
      snap.malloced_memory_bytes = intNumber(h.malloced_memory);
      snap.peak_malloced_memory_bytes = intNumber(h.peak_malloced_memory);
      snap.external_memory_bytes = intNumber(h.external_memory);
      snap.native_contexts = intNumber(h.number_of_native_contexts);
      snap.detached_contexts = intNumber(h.number_of_detached_contexts);
      snap.global_handles_size_bytes = intNumber(h.total_global_handles_size);
      snap.used_global_handles_size_bytes = intNumber(h.used_global_handles_size);
    } catch (err) {
      noteError('heap_statistics', err);
    }
    try {
      const spaces = v8.getHeapSpaceStatistics();
      for (const sp of spaces) {
        const name = safeSpaceName(sp.space_name);
        snap.spaces[name] = {
          size_bytes: intNumber(sp.space_size),
          used_bytes: intNumber(sp.space_used_size),
          available_bytes: intNumber(sp.space_available_size),
          physical_bytes: intNumber(sp.physical_space_size),
        };
      }
    } catch (err) {
      noteError('heap_space_statistics', err);
    }
    return snap;
  }

  /* ---------- stdout marker observation for per-turn snapshots ---------- */

  const turnSnapshots = [];
  const seenTurns = new Set();
  let stdoutWritesObserved = 0;
  let duplicateTurnMarkers = 0;
  let stdoutHookActive = false;
  let tail = '';

  function observeChunk(chunk, encoding) {
    let text = '';
    if (typeof chunk === 'string') {
      text = chunk;
    } else if (Buffer.isBuffer(chunk)) {
      text = chunk.toString(encoding && Buffer.isEncoding(encoding) ? encoding : 'utf8');
    } else if (chunk instanceof Uint8Array) {
      text = Buffer.from(chunk).toString('utf8');
    } else {
      return;
    }
    if (!text) return;
    const combined = tail + text;
    // Keep only a tiny boundary tail so a marker split across writes is seen.
    // No output text is retained beyond this transient local string.
    const markerRe = /ENDREPLY(\d{4})/g;
    let match;
    while ((match = markerRe.exec(combined)) !== null) {
      const turn = Number.parseInt(match[1], 10);
      if (!Number.isFinite(turn) || turn < 0 || turn > 9999) continue;
      if (seenTurns.has(turn)) {
        duplicateTurnMarkers += 1;
        continue;
      }
      seenTurns.add(turn);
      const snap = memorySnapshot();
      snap.turn = turn;
      snap.gc_events_total = gcStats.total_events;
      turnSnapshots.push(snap);
    }
    // Keep at most 11 boundary characters: a complete 12-character marker is
    // not re-scanned, while a marker split across writes is still joined.
    tail = combined.slice(-11);
  }

  function writeArgsChunk(args) {
    if (!args || args.length < 2) return;
    if (args[0] !== 1) return;
    const data = args[1];
    if (typeof data === 'string') {
      const enc = typeof args[3] === 'string' ? args[3] : undefined;
      observeChunk(data, enc);
    } else if (Buffer.isBuffer(data) || data instanceof Uint8Array) {
      let buf = data;
      if (typeof args[2] === 'number' && typeof args[3] === 'number') {
        const offset = args[2];
        const length = args[3];
        if (offset >= 0 && length >= 0 && offset + length <= data.length) {
          buf = data.subarray(offset, offset + length);
        }
      }
      observeChunk(buf);
    }
  }

  try {
    const originalWrite = process.stdout.write;
    if (typeof originalWrite === 'function') {
      process.stdout.write = function patchedWrite(chunk, encoding, callback) {
        try {
          stdoutWritesObserved += 1;
          observeChunk(chunk, typeof encoding === 'string' ? encoding : undefined);
        } catch (err) {
          noteError('stdout_observe', err);
        }
        return originalWrite.apply(this, arguments);
      };
      stdoutHookActive = true;
    }
    if (process.stdout && typeof process.stdout._write === 'function') {
      const originalStreamWrite = process.stdout._write;
      process.stdout._write = function patchedStreamWrite(chunk, encoding, callback) {
        try {
          stdoutWritesObserved += 1;
          observeChunk(chunk, typeof encoding === 'string' ? encoding : undefined);
        } catch (err) {
          noteError('stdout_stream_observe', err);
        }
        return originalStreamWrite.apply(this, arguments);
      };
      stdoutHookActive = true;
    }
    if (typeof fs.writeSync === 'function') {
      const originalWriteSync = fs.writeSync;
      fs.writeSync = function patchedWriteSync() {
        try {
          stdoutWritesObserved += 1;
          writeArgsChunk(arguments);
        } catch (err) {
          noteError('fs_write_sync_observe', err);
        }
        return originalWriteSync.apply(this, arguments);
      };
      stdoutHookActive = true;
    }
  } catch (err) {
    noteError('stdout_hook_setup', err);
  }

  /* ---------- periodic memory samples ---------- */

  const memorySummary = {
    samples_count: 0,
    first: null,
    last: null,
    peak: {},
    first_spaces_used_bytes: {},
    last_spaces_used_bytes: {},
    peak_spaces_used_bytes: {},
    max_native_contexts: 0,
    max_detached_contexts: 0,
  };
  const peakFields = [
    'rss_bytes',
    'heap_total_bytes',
    'heap_used_bytes',
    'external_bytes',
    'array_buffers_bytes',
    'total_heap_size_bytes',
    'total_physical_size_bytes',
    'malloced_memory_bytes',
    'peak_malloced_memory_bytes',
    'external_memory_bytes',
    'global_handles_size_bytes',
    'used_global_handles_size_bytes',
  ];
  for (const field of peakFields) memorySummary.peak[field] = null;

  function addMemorySample(snap) {
    memorySummary.samples_count += 1;
    if (memorySummary.first === null) {
      memorySummary.first = snap;
      for (const [name, sp] of Object.entries(snap.spaces || {})) {
        memorySummary.first_spaces_used_bytes[name] = sp.used_bytes;
      }
    }
    memorySummary.last = snap;
    for (const field of peakFields) {
      const v = snap[field];
      if (v === null || v === undefined) continue;
      if (memorySummary.peak[field] === null || v > memorySummary.peak[field]) {
        memorySummary.peak[field] = v;
      }
    }
    for (const [name, sp] of Object.entries(snap.spaces || {})) {
      const used = sp.used_bytes;
      if (used === null || used === undefined) continue;
      const oldPeak = memorySummary.peak_spaces_used_bytes[name];
      if (oldPeak === undefined || used > oldPeak) {
        memorySummary.peak_spaces_used_bytes[name] = used;
      }
    }
    memorySummary.last_spaces_used_bytes = {};
    for (const [name, sp] of Object.entries(snap.spaces || {})) {
      memorySummary.last_spaces_used_bytes[name] = sp.used_bytes;
    }
    if (snap.native_contexts !== null && snap.native_contexts > memorySummary.max_native_contexts) {
      memorySummary.max_native_contexts = snap.native_contexts;
    }
    if (snap.detached_contexts !== null && snap.detached_contexts > memorySummary.max_detached_contexts) {
      memorySummary.max_detached_contexts = snap.detached_contexts;
    }
  }

  /* ---------- local in-process CPU profiler aggregation ---------- */

  const CATEGORY_NAMES = [
    'app_js',
    'node_builtin_js',
    'other_js',
    'probe_js',
    'gc',
    'native',
    'idle',
    'program',
  ];
  const categoryCounts = {};
  const categorySegmentPresence = {};
  for (const name of CATEGORY_NAMES) {
    categoryCounts[name] = 0;
    categorySegmentPresence[name] = 0;
  }

  const familyAgg = new Map(); // family -> { samples, segments_present }
  const lineAgg = new Map(); // "label:line:column" -> { script_label, line, column, samples, segments_present }
  let profileSegmentsClosed = 0;
  let profileSamplesTotal = 0;
  let profilerStarted = false;
  let profilerRotating = false;
  let profilerSession = null;
  let profilerTimer = null;

  function scriptLabelFromUrl(url) {
    if (!url) return null;
    if (url === probeUrl) return 'probe';
    if (url.indexOf('file://') === 0) {
      if (/\/app\.js(?:[?#]|$)/.test(url)) return 'app_bundle';
      if (/\/index\.js(?:[?#]|$)/.test(url)) return 'index_bundle';
      if (/\/npm-loader\.js(?:[?#]|$)/.test(url)) return 'loader_bundle';
      return 'other_file_script';
    }
    return null;
  }

  function builtinModuleFamily(url) {
    const u = url.toLowerCase();
    if (u.indexOf('fs') !== -1 || u.indexOf('/file') !== -1) return 'fs';
    if (u.indexOf('stream') !== -1) return 'streams';
    if (
      u.indexOf('_http') !== -1 ||
      u.indexOf('http') !== -1 ||
      u.indexOf('net') !== -1 ||
      u.indexOf('tls') !== -1 ||
      u.indexOf('dns') !== -1 ||
      u.indexOf('dgram') !== -1 ||
      u.indexOf('undici') !== -1
    ) {
      return 'network';
    }
    if (u.indexOf('crypto') !== -1 || u.indexOf('hash') !== -1) return 'crypto';
    if (u.indexOf('zlib') !== -1 || u.indexOf('brotli') !== -1) return 'compression';
    if (u.indexOf('readline') !== -1 || u.indexOf('tty') !== -1) return 'terminal_io';
    if (u.indexOf('child_process') !== -1) return 'process_spawn';
    if (u.indexOf('module') !== -1 || u.indexOf('esm') !== -1 || u.indexOf('loader') !== -1) return 'module_loader';
    if (u.indexOf('buffer') !== -1) return 'buffer_bytes';
    if (u.indexOf('path') !== -1) return 'path';
    if (u.indexOf('url') !== -1) return 'url';
    if (u.indexOf('util') !== -1 || u.indexOf('inspect') !== -1) return 'util';
    if (u.indexOf('timer') !== -1) return 'timers';
    if (u.indexOf('process') !== -1) return 'process';
    if (u.indexOf('event') !== -1) return 'events';
    if (u.indexOf('worker') !== -1 || u.indexOf('cluster') !== -1) return 'worker';
    if (u.indexOf('perf') !== -1 || u.indexOf('inspector') !== -1) return 'diagnostics';
    if (u.indexOf('/internal/') !== -1) return 'node_internal_other';
    return 'node_builtin_api';
  }

  const FUNCTION_FAMILY_PATTERNS = [
    [/^JSON(?:\.|$)/, 'json'],
    [/^RegExp(?:\.|$)|RegExp|regexp/, 'regexp'],
    [/Buffer|Uint8Array|Int8Array|Uint16Array|Uint32Array|DataView|ArrayBuffer|TextEncoder|TextDecoder|TypedArray/, 'buffer_bytes'],
    [/^String(?:\.|$)|^Number(?:\.|$)|^Boolean(?:\.|$)|^BigInt(?:\.|$)/, 'primitive_wrappers'],
    [/String\.prototype|charCodeAt|codePointAt|fromCharCode|fromCodePoint/, 'string_ops'],
    [/Array\.prototype|Array\.isArray|Array\.from|Array\.of/, 'array_ops'],
    [/Object\.(?:keys|values|entries|assign|create|defineProperty|getPrototypeOf|freeze|seal|fromEntries|hasOwn)/, 'object_ops'],
    [/Map\.prototype|Set\.prototype|WeakMap|WeakSet/, 'map_set'],
    [/Promise|nextTick|runMicrotasks/, 'promise_microtasks'],
    [/Error|captureStackTrace|prepareStackTrace/, 'errors_stack'],
    [/^(?:parseInt|parseFloat|isNaN|isFinite)$/, 'number_ops'],
    [/^Math(?:\.|$)/, 'math'],
    [/^Date(?:\.|$)/, 'date'],
    [/^Intl(?:\.|$)/, 'intl'],
    [/^(?:encodeURI|decodeURI|encodeURIComponent|decodeURIComponent|escape|unescape)$/, 'uri'],
    [
      /^(?:slice|substring|substr|indexOf|lastIndexOf|includes|startsWith|endsWith|split|replace|replaceAll|trim|trimStart|trimEnd|toLowerCase|toUpperCase|concat|repeat|padStart|padEnd|charAt|localeCompare|normalize)$/,
      'string_ops',
    ],
    [
      /^(?:push|pop|shift|unshift|splice|map|filter|reduce|reduceRight|forEach|find|findIndex|findLast|some|every|sort|join|flat|flatMap|at|fill|copyWithin)$/,
      'array_ops',
    ],
    [/^(?:parse|stringify)$/, 'json'],
  ];

  function functionFamily(functionName) {
    if (typeof functionName !== 'string' || !functionName) return null;
    for (const [re, family] of FUNCTION_FAMILY_PATTERNS) {
      if (re.test(functionName)) return family;
    }
    return null;
  }

  function nativeFunctionFamily(functionName) {
    const name = typeof functionName === 'string' ? functionName : '';
    if (/json/i.test(name)) return 'json';
    if (/hash|sha|digest|crypto|hmac/i.test(name)) return 'crypto';
    if (/write|read|open|close|stat/i.test(name)) return 'fs';
    if (/buffer|fill|copy|byte/i.test(name)) return 'buffer_bytes';
    if (/regexp|regex/i.test(name)) return 'regexp';
    if (/sort|compare/i.test(name)) return 'array_ops';
    if (/string|utf8|char/i.test(name)) return 'string_ops';
    if (/parse|stringify/i.test(name)) return 'json';
    return 'native_runtime';
  }

  /*
   * Reduce one V8 CPU profile frame to fixed labels only. No function name,
   * script URL, source text or path leaves this function.
   */
  function classifyFrame(frame) {
    const functionName = typeof frame.functionName === 'string' ? frame.functionName : '';
    const url = typeof frame.url === 'string' ? frame.url : '';
    const rawLine = typeof frame.lineNumber === 'number' ? frame.lineNumber : -1;
    const rawColumn = typeof frame.columnNumber === 'number' ? frame.columnNumber : -1;

    if (url === '') {
      if (functionName === '(garbage collector)') {
        return { category: 'gc', family: 'gc' };
      }
      if (functionName === '(idle)') {
        return { category: 'idle', family: 'idle' };
      }
      if (functionName === '(program)' || functionName === '(root)') {
        return { category: 'program', family: 'program' };
      }
      if (rawLine < 0) {
        return { category: 'native', family: nativeFunctionFamily(functionName) };
      }
      return { category: 'other_js', family: functionFamily(functionName) || 'other_script' };
    }

    if (url === probeUrl) {
      return { category: 'probe_js', family: 'probe_instrumentation' };
    }

    if (url.indexOf('node:') === 0) {
      const nameFamily = functionFamily(functionName);
      const moduleFamily = builtinModuleFamily(url);
      return {
        category: 'node_builtin_js',
        family: nameFamily && moduleFamily === 'node_builtin_api' ? nameFamily : moduleFamily,
      };
    }

    const label = scriptLabelFromUrl(url);
    if (label === 'app_bundle' || label === 'index_bundle' || label === 'loader_bundle') {
      const line = rawLine >= 0 ? rawLine + 1 : null;
      const column = rawColumn >= 0 ? rawColumn + 1 : null;
      return {
        category: 'app_js',
        family: functionFamily(functionName) || 'app_code',
        script_label: label,
        line,
        column,
      };
    }

    if (label === 'other_file_script' || label !== null) {
      return { category: 'other_js', family: functionFamily(functionName) || 'other_script' };
    }

    return { category: 'other_js', family: functionFamily(functionName) || 'other_script' };
  }

  function aggregateProfile(profile) {
    if (!profile || !Array.isArray(profile.nodes) || !Array.isArray(profile.samples)) return;
    const nodeInfo = new Map();
    for (const node of profile.nodes) {
      if (!node || node.id === undefined) continue;
      try {
        nodeInfo.set(node.id, classifyFrame(node.callFrame || {}));
      } catch (err) {
        noteError('profile_classify', err);
        nodeInfo.set(node.id, { category: 'other_js', family: 'other_script' });
      }
    }

    const segCats = {};
    const segFams = {};
    const segLines = {};
    let segSamples = 0;
    for (const id of profile.samples) {
      const info = nodeInfo.get(id);
      if (!info) continue;
      segSamples += 1;
      segCats[info.category] = (segCats[info.category] || 0) + 1;
      segFams[info.family] = (segFams[info.family] || 0) + 1;
      if (info.category === 'app_js' && info.line !== null && info.column !== null) {
        const key = info.script_label + ':' + String(info.line) + ':' + String(info.column);
        const existing = segLines[key] || {
          script_label: info.script_label,
          line: info.line,
          column: info.column,
          samples: 0,
        };
        existing.samples += 1;
        segLines[key] = existing;
      }
    }
    if (segSamples <= 0) return;

    for (const name of CATEGORY_NAMES) {
      const count = segCats[name] || 0;
      categoryCounts[name] += count;
      if (count > 0) categorySegmentPresence[name] += 1;
    }
    for (const [family, count] of Object.entries(segFams)) {
      let entry = familyAgg.get(family);
      if (!entry) {
        entry = { samples: 0, segments_present: 0 };
        familyAgg.set(family, entry);
      }
      entry.samples += count;
      entry.segments_present += 1;
    }
    for (const [key, lineInfo] of Object.entries(segLines)) {
      let entry = lineAgg.get(key);
      if (!entry) {
        entry = {
          script_label: lineInfo.script_label,
          line: lineInfo.line,
          column: lineInfo.column,
          samples: 0,
          segments_present: 0,
        };
        lineAgg.set(key, entry);
      }
      entry.samples += lineInfo.samples;
      entry.segments_present += 1;
    }
    profileSegmentsClosed += 1;
    profileSamplesTotal += segSamples;
  }

  function startProfilerSession() {
    try {
      profilerSession = new inspector.Session();
      profilerSession.connect();
    } catch (err) {
      noteError('inspector_connect', err);
      profilerSession = null;
      return;
    }
    try {
      profilerSession.post('Profiler.enable', (err) => {
        if (err) {
          noteError('profiler_enable', err);
          return;
        }
        try {
          profilerSession.post('Profiler.setSamplingInterval', { interval: 1000 }, (err2) => {
            if (err2) {
              noteError('profiler_interval', err2);
              return;
            }
            try {
              profilerSession.post('Profiler.start', (err3) => {
                if (err3) {
                  noteError('profiler_start', err3);
                  return;
                }
                profilerStarted = true;
                profilerTimer = setInterval(rotateProfilerSegment, segmentMs);
                if (typeof profilerTimer.unref === 'function') profilerTimer.unref();
              });
            } catch (err3) {
              noteError('profiler_start_call', err3);
            }
          });
        } catch (err2) {
          noteError('profiler_interval_call', err2);
        }
      });
    } catch (err) {
      noteError('profiler_enable_call', err);
    }
  }

  function rotateProfilerSegment() {
    if (stopped || profilerRotating || !profilerStarted || !profilerSession) return;
    profilerRotating = true;
    try {
      profilerSession.post('Profiler.stop', (err, result) => {
        try {
          if (err) {
            noteError('profiler_stop', err);
          } else if (result && result.profile) {
            aggregateProfile(result.profile);
            // result.profile is intentionally dropped here; never saved.
          }
        } catch (err2) {
          noteError('profiler_aggregate', err2);
        }
        if (stopped || !profilerSession) {
          profilerRotating = false;
          return;
        }
        try {
          profilerSession.post('Profiler.start', (err3) => {
            if (err3) noteError('profiler_restart', err3);
            profilerRotating = false;
          });
        } catch (err3) {
          noteError('profiler_restart_call', err3);
          profilerRotating = false;
        }
      });
    } catch (err) {
      noteError('profiler_stop_call', err);
      profilerRotating = false;
    }
  }

  /* ---------- timers / finalization ---------- */

  let stopped = false;
  let sampleTimer = null;

  function takeSample() {
    try {
      const snap = memorySnapshot();
      addMemorySample(snap);
    } catch (err) {
      noteError('periodic_sample', err);
    }
  }

  let sampleTimerStarted = false;
  function startSampling() {
    takeSample();
    sampleTimer = setInterval(takeSample, sampleMs);
    if (typeof sampleTimer.unref === 'function') sampleTimer.unref();
    sampleTimerStarted = true;
  }

  function eventLoopDelaySummary() {
    if (!eld || !eldEnabled) {
      return { enabled: false, resolution_ms: 20 };
    }
    let out = {
      enabled: true,
      resolution_ms: 20,
      profiling_diagnostic_only: true,
    };
    try {
      eld.disable();
      const delayValue = (v) => {
        // monitorEventLoopDelay histogram values are nanoseconds.
        if (typeof v !== 'number' || !Number.isFinite(v) || v < 0 || v > 1e15) return null;
        return finiteNumber(v / 1e6, 3);
      };
      out.min_ms = delayValue(eld.min);
      out.max_ms = delayValue(eld.max);
      out.mean_ms = delayValue(eld.mean);
      out.stddev_ms = delayValue(eld.stddev);
      out.p50_ms = delayValue(eld.percentile(50));
      out.p99_ms = delayValue(eld.percentile(99));
    } catch (err) {
      noteError('event_loop_delay_read', err);
    }
    return out;
  }

  function buildReport() {
    // Flush any queued GC performance entries before reading counters.
    try {
      if (gcObserver && typeof gcObserver.takeRecords === 'function') gcObserver.takeRecords();
    } catch (err) {
      noteError('gc_take_records', err);
    }
    const exitSnapshot = memorySnapshot();
    const families = [];
    for (const [family, entry] of familyAgg.entries()) {
      families.push({
        family,
        samples: entry.samples,
        segments_present: entry.segments_present,
      });
    }
    families.sort((a, b) => b.samples - a.samples || a.family.localeCompare(b.family));
    const lines = [];
    for (const entry of lineAgg.values()) {
      lines.push({
        script_label: entry.script_label,
        line: entry.line,
        column: entry.column,
        samples: entry.samples,
        segments_present: entry.segments_present,
      });
    }
    lines.sort(
      (a, b) =>
        b.samples - a.samples ||
        a.script_label.localeCompare(b.script_label) ||
        a.line - b.line ||
        a.column - b.column
    );
    for (const item of [...families, ...lines]) {
      item.segments_present = intNumber(item.segments_present) || 0;
      item.repeated_across_segments =
        profileSegmentsClosed > 0 &&
        item.segments_present >= Math.max(2, Math.ceil(profileSegmentsClosed * 0.5));
    }
    const categories = {};
    for (const name of CATEGORY_NAMES) {
      categories[name] = {
        samples: categoryCounts[name],
        segments_present: categorySegmentPresence[name],
      };
    }
    const totalSamples = Object.values(categories).reduce((sum, item) => sum + item.samples, 0);
    const jsSamples =
      (categoryCounts.app_js || 0) +
      (categoryCounts.node_builtin_js || 0) +
      (categoryCounts.other_js || 0);
    const gcSamples = categoryCounts.gc || 0;
    const nativeSamples = categoryCounts.native || 0;
    const otherNonJs = (categoryCounts.idle || 0) + (categoryCounts.program || 0) + (categoryCounts.probe_js || 0);

    return {
      schema: 'ozma-js-j12-probe/1',
      opt_in: true,
      calibration: {
        forced_gc_used: false,
        sample_interval_ms: sampleMs,
        profiler_segment_ms: segmentMs,
        profiler_sampling_interval_us: 1000,
        inspector_mode: 'local in-process node:inspector Session.connect()',
        network_debugger: false,
      },
      identity: {
        pid: process.pid,
        ppid: process.ppid,
        runtime_version: process.version,
        v8_version: process.versions.v8,
        platform: process.platform,
        arch: process.arch,
        main_thread: true,
        probe_boot_count: 1,
        opt_in_verified: true,
        node_options_has_require: nodeOptionsHasRequire,
        app_child_env_flag: process.env.COPILOT_RUN_APP === '1',
        loader_pid_env_matches_ppid: process.env.COPILOT_LOADER_PID === String(process.ppid),
        preload_sha256: sha256File(preloadPath),
        self_exe_sha256: sha256File('/proc/self/exe'),
        entry_script_sha256: entryScriptSha,
        entry_script_bytes: entryScriptBytes,
      },
      probes: {
        gc_observer_connected: gcStats.observer_connected,
        gc_observer_events: gcStats.total_events,
        heap_statistics_calls: heapStatisticsCalls,
        event_loop_delay_enabled: eldEnabled,
        stdout_marker_hook_active: stdoutHookActive,
        stdout_writes_observed: stdoutWritesObserved,
        periodic_sampler_started: sampleTimerStarted,
        inspector_session_connected: profilerSession !== null,
        profiler_started: profilerStarted,
        profiler_segments_closed: profileSegmentsClosed,
        probe_turns_observed: turnSnapshots.length,
        duplicate_turn_markers: duplicateTurnMarkers,
      },
      heap: {
        ...memorySummary,
        exit_snapshot: exitSnapshot,
      },
      gc: gcStats,
      event_loop_delay: eventLoopDelaySummary(),
      turns: turnSnapshots,
      cpu_profile: {
        samples_total: totalSamples,
        segments_closed: profileSegmentsClosed,
        categories,
        js_vs_gc_vs_native: {
          js_samples: jsSamples,
          gc_samples: gcSamples,
          native_samples: nativeSamples,
          idle_program_probe_samples: otherNonJs,
          js_share: totalSamples > 0 ? finiteNumber(jsSamples / totalSamples, 4) : null,
          gc_share: totalSamples > 0 ? finiteNumber(gcSamples / totalSamples, 4) : null,
          native_share: totalSamples > 0 ? finiteNumber(nativeSamples / totalSamples, 4) : null,
        },
        families,
        app_source_positions: lines,
        last_inflight_segment_not_closed: !stopped ? false : true,
        profile_note:
          'CPU-profiler sample counts only; source positions are V8 call-frame function start positions, not timestamps or speed measurements. The in-flight segment at process exit is not included.',
      },
      errors,
    };
  }

  function finalizeAndWrite() {
    if (stopped) return;
    stopped = true;
    try {
      if (sampleTimer) clearInterval(sampleTimer);
      if (profilerTimer) clearInterval(profilerTimer);
    } catch {}
    let report;
    try {
      report = buildReport();
    } catch (err) {
      noteError('build_report', err);
      report = {
        schema: 'ozma-js-j12-probe/1',
        opt_in: true,
        identity: { pid: process.pid, ppid: process.ppid, runtime_version: process.version },
        errors,
        probe_failed: true,
      };
    }
    try {
      fs.writeFileSync(outPath, JSON.stringify(report), { encoding: 'utf8', mode: 0o600 });
    } catch {
      // Nothing else can be done at exit; parent detects missing aggregate file.
    }
    try {
      if (profilerSession) profilerSession.disconnect();
    } catch {}
  }

  try {
    startSampling();
  } catch (err) {
    noteError('sampler_start', err);
  }
  try {
    startProfilerSession();
  } catch (err) {
    noteError('profiler_setup', err);
  }
  process.on('exit', finalizeAndWrite);
})();
