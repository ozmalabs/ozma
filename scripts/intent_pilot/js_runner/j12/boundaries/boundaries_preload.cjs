'use strict';

// J12 diagnostic preload for measured string-birth boundaries.
//
// This file is inert unless OZMA_J12_BOUNDARIES=1 and it is loaded on the main
// thread. It wraps a fixed set of existing builtins with transparent wrappers:
// the original function is invoked with the exact `this` and arguments, and
// its return value or exception is passed through unchanged.
//
// Observation is metadata-only and bounded:
//   - counts primitive string outputs >= 16,384 UTF-16 code units (16 KiB of
//     ASCII) and their length buckets;
//   - hashes large strings with SHA-256 for repeat detection; no content,
//     argument values, buffers, stacks, paths, or environment values are kept;
//   - optionally attributes the immediate caller via node:util.getCallSites
//     to app.js / runtime / dependencies / other / unknown; no frame text is
//     retained or written;
//   - checks only boolean marker presence (generated-code, fence, end-marker,
//     prompt-marker) without storing matched text;
//   - records bounded digest-match movement edges between producer and
//     consumer operations, including string/binary boundary ops;
//   - computes a conservative retention-potential signal from repeat/reuse and
//     marker observations, not from heap or content inspection.
//
// A reentrancy guard covers all metadata work so it can never observe itself.
// The original call runs outside the guard so wrapper behavior and nested
// application calls are unaffected. The sanitized report is written on normal
// process exit to OZMA_J12_OUT if set. Nothing is printed to stdout/stderr.

(function activate() {
  try {
    const { isMainThread } = require('node:worker_threads');
    if (!isMainThread) return;
  } catch {
    return;
  }
  if (process.env.OZMA_J12_BOUNDARIES !== '1') return;
  const appChild = process.env.COPILOT_RUN_APP === '1';
  if (!appChild && process.env.OZMA_J12_ALLOW_NON_CHILD !== '1') return;

  const fs = require('node:fs');
  const path = require('node:path');
  const crypto = require('node:crypto');
  const util = require('node:util');
  const url = require('node:url');

  const THRESHOLD = 16 * 1024;
  const MAX_DIGEST_ENTRIES = 4096;
  const MAX_BINARY_ENTRIES = 1024;
  const MAX_EDGE_ENTRIES = 256;
  const MAX_REPEAT_GROUPS = 12;
  const MAX_REPORT_EDGES = 32;
  const MAX_SPLIT_ELEMENTS = 4096;
  const CALLER_CAPTURE = process.env.OZMA_J12_ATTRIBUTION === '1';
  const OUT_PATH = process.env.OZMA_J12_OUT || '';

  const createHash = crypto.createHash;
  const reflectApply = Reflect.apply;
  const defineProperty = Object.defineProperty;
  const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  const jsonStringify = JSON.stringify;
  const writeFileSync = fs.writeFileSync;
  const realpathSync = fs.realpathSync;
  const fileURLToPath = url.fileURLToPath;
  const pathToFileURL = url.pathToFileURL;
  const hasOwn = Object.prototype.hasOwnProperty;
  const getCallSites =
    typeof util.getCallSites === 'function' ? util.getCallSites : null;
  const isArrayBufferView =
    typeof ArrayBuffer === 'function' && typeof ArrayBuffer.isView === 'function'
      ? ArrayBuffer.isView.bind(ArrayBuffer)
      : function () {
          return false;
        };
  const arrayBufferCtor =
    typeof ArrayBuffer === 'function' ? ArrayBuffer : null;
  const sharedArrayBufferCtor =
    typeof SharedArrayBuffer === 'function' ? SharedArrayBuffer : null;
  const uint8ArrayCtor =
    typeof Uint8Array === 'function' ? Uint8Array : null;
  const objectToString = Object.prototype.toString;

  function safePathToUrl(value) {
    try {
      return pathToFileURL(value).href;
    } catch {
      return '';
    }
  }

  let selfPath = __filename;
  try {
    selfPath = realpathSync(__filename);
  } catch {
    // Keep __filename if realpath is unavailable.
  }
  const selfNames = new Set([
    __filename,
    selfPath,
    safePathToUrl(__filename),
    safePathToUrl(selfPath),
  ]);

  let packageRoot = process.env.OZMA_J12_PACKAGE_ROOT || '';
  if (!packageRoot && process.argv[1]) {
    try {
      packageRoot = path.dirname(path.resolve(process.argv[1]));
    } catch {
      packageRoot = '';
    }
  }
  if (packageRoot) {
    try {
      packageRoot = realpathSync(packageRoot);
    } catch {
      // Keep the resolved path if the root cannot be canonicalized.
    }
  }
  const appPath = packageRoot ? path.join(packageRoot, 'app.js') : '';
  const appUrl = appPath ? safePathToUrl(appPath) : '';
  const rootPrefix = packageRoot ? packageRoot + path.sep : '';

  const CALLER_KEYS = [
    'app_js',
    'runtime',
    'dependencies',
    'other',
    'unknown',
    'not_collected',
  ];
  const MARKER_KEYS = [
    'generated_code',
    'fence',
    'end_marker',
    'prompt_marker',
  ];
  const MARKER_LITERALS = [
    'const record_',
    '```ts',
    'ENDREPLY',
    'CTXMARK_',
  ];

  function makeCallerCounts() {
    return {
      app_js: 0,
      runtime: 0,
      dependencies: 0,
      other: 0,
      unknown: 0,
      not_collected: 0,
    };
  }

  function makeMarkerCounts() {
    return {
      generated_code: 0,
      fence: 0,
      end_marker: 0,
      prompt_marker: 0,
    };
  }

  function makeOpStats() {
    return {
      calls: 0,
      string_outputs: 0,
      large_string_outputs: 0,
      large_output_bytes: 0,
      large_outputs_primitive_string_this: 0,
      large_outputs_args_undefined_or_integer: 0,
      large_output_buckets: {
        ge16k_lt64k: 0,
        ge64k_lt256k: 0,
        ge256k_lt1m: 0,
        ge1m: 0,
      },
      large_output_elements: 0,
      large_output_element_bytes: 0,
      split_element_scan_truncated: 0,
      callers: makeCallerCounts(),
      markers: makeMarkerCounts(),
      repeat_digest_outputs: 0,
      output_reobserved_as_output: 0,
      output_reused_as_input: 0,
      large_input_calls: 0,
      large_input_bytes: 0,
      string_input_reobserved: 0,
      markers_input: makeMarkerCounts(),
      large_binary_outputs: 0,
      large_binary_output_bytes: 0,
      large_binary_input_calls: 0,
      large_binary_input_bytes: 0,
      binary_roundtrip_hits: 0,
      errors: 0,
    };
  }

  const OP_SPECS = [
    {
      name: 'Buffer.prototype.toString',
      mode: 'birth',
      method: true,
      key: 'toString',
      target: function () {
        return typeof Buffer === 'function' ? Buffer.prototype : null;
      },
      byteInput: 'this',
    },
    {
      name: 'JSON.stringify',
      mode: 'birth',
      method: false,
      key: 'stringify',
      target: function () {
        return JSON;
      },
    },
    {
      name: 'JSON.parse',
      mode: 'consume',
      method: false,
      key: 'parse',
      target: function () {
        return JSON;
      },
      consumeStringArg0: true,
    },
    {
      name: 'TextDecoder.prototype.decode',
      mode: 'birth',
      method: true,
      key: 'decode',
      target: function () {
        return typeof TextDecoder === 'function'
          ? TextDecoder.prototype
          : null;
      },
      byteInput: 'arg0',
    },
    {
      name: 'String.prototype.slice',
      mode: 'birth',
      method: true,
      key: 'slice',
      target: function () {
        return String.prototype;
      },
      stringInputThis: true,
    },
    {
      name: 'String.prototype.substring',
      mode: 'birth',
      method: true,
      key: 'substring',
      target: function () {
        return String.prototype;
      },
      stringInputThis: true,
    },
    {
      name: 'String.prototype.split',
      mode: 'birthArray',
      method: true,
      key: 'split',
      target: function () {
        return String.prototype;
      },
      stringInputThis: true,
    },
    {
      name: 'Array.prototype.join',
      mode: 'birth',
      method: true,
      key: 'join',
      target: function () {
        return Array.prototype;
      },
    },
    {
      name: 'Buffer.from',
      mode: 'consumeBinaryOut',
      method: false,
      key: 'from',
      target: function () {
        return typeof Buffer === 'function' ? Buffer : null;
      },
      consumeStringArg0: true,
      byteOutput: true,
    },
    {
      name: 'Buffer.byteLength',
      mode: 'consume',
      method: false,
      key: 'byteLength',
      target: function () {
        return typeof Buffer === 'function' ? Buffer : null;
      },
      consumeStringArg0: true,
    },
    {
      name: 'TextEncoder.prototype.encode',
      mode: 'consumeBinaryOut',
      method: true,
      key: 'encode',
      target: function () {
        return typeof TextEncoder === 'function'
          ? TextEncoder.prototype
          : null;
      },
      consumeStringArg0: true,
      byteOutput: true,
    },
  ];

  const ops = new Map();
  for (let i = 0; i < OP_SPECS.length; i += 1) {
    ops.set(OP_SPECS[i].name, makeOpStats());
  }

  const digestIndex = new Map();
  const binaryIndex = new Map();
  const stringEdges = new Map();
  const binaryEdges = new Map();
  let digestOverflow = 0;
  let binaryOverflow = 0;
  let edgeOverflow = 0;
  let busy = false;

  function normalizeScriptName(scriptName) {
    if (typeof scriptName !== 'string' || scriptName.length === 0) return '';
    if (scriptName.startsWith('file://')) {
      try {
        return fileURLToPath(scriptName);
      } catch {
        return scriptName;
      }
    }
    return scriptName;
  }

  function classifyCaller() {
    if (!CALLER_CAPTURE || getCallSites === null) return 'not_collected';
    let frames;
    try {
      frames = getCallSites(8);
    } catch {
      return 'unknown';
    }
    if (!frames || typeof frames.length !== 'number') return 'unknown';
    for (let i = 0; i < frames.length; i += 1) {
      const frame = frames[i];
      if (!frame) continue;
      const raw =
        typeof frame.scriptName === 'string' ? frame.scriptName : '';
      if (!raw) {
        // The first non-preload frame with no script name is unknown; do not
        // walk further to an unrelated older frame.
        return 'unknown';
      }
      const name = normalizeScriptName(raw);
      if (
        name === __filename ||
        name === selfPath ||
        selfNames.has(raw) ||
        selfNames.has(name)
      ) {
        continue;
      }
      if (
        (appPath && name === appPath) ||
        (appUrl && (raw === appUrl || name === appUrl))
      ) {
        return 'app_js';
      }
      if (
        name.startsWith('node:') ||
        name.startsWith('internal/') ||
        name.startsWith('<') ||
        name === 'native'
      ) {
        return 'runtime';
      }
      if (
        (packageRoot && name === packageRoot) ||
        (rootPrefix && name.startsWith(rootPrefix)) ||
        name.indexOf('/node_modules/') !== -1 ||
        name.indexOf('\\node_modules\\') !== -1
      ) {
        return 'dependencies';
      }
      if (name.startsWith('/') || /^[A-Za-z]:[\\/]/.test(name)) {
        return 'other';
      }
      return 'dependencies';
    }
    return 'unknown';
  }

  function computeStringDigest(str) {
    try {
      return createHash('sha256').update(str, 'utf8').digest('hex');
    } catch {
      return '';
    }
  }

  function viewByteLength(value) {
    if (value === null || value === undefined || typeof value !== 'object') {
      return 0;
    }
    try {
      if (isArrayBufferView(value)) {
        const length = value.byteLength;
        return typeof length === 'number' && length >= 0 ? length : 0;
      }
      if (
        (arrayBufferCtor && value instanceof arrayBufferCtor) ||
        (sharedArrayBufferCtor && value instanceof sharedArrayBufferCtor)
      ) {
        const length = value.byteLength;
        return typeof length === 'number' && length >= 0 ? length : 0;
      }
      const tag = objectToString.call(value);
      if (tag === '[object ArrayBuffer]' || tag === '[object SharedArrayBuffer]') {
        const length = value.byteLength;
        return typeof length === 'number' && length >= 0 ? length : 0;
      }
    } catch {
      return 0;
    }
    return 0;
  }

  function computeBinaryDigest(value) {
    try {
      let view = value;
      if (!isArrayBufferView(value)) {
        if (!uint8ArrayCtor || viewByteLength(value) === 0) return '';
        view = new uint8ArrayCtor(value);
      }
      const hash = createHash('sha256');
      hash.update(view);
      return hash.digest('hex');
    } catch {
      return '';
    }
  }

  function markerMask(str) {
    let mask = 0;
    for (let i = 0; i < MARKER_LITERALS.length; i += 1) {
      if (str.indexOf(MARKER_LITERALS[i]) !== -1) mask |= 1 << i;
    }
    return mask;
  }

  function incrementMarkersFromMask(counter, mask) {
    for (let i = 0; i < MARKER_KEYS.length; i += 1) {
      if ((mask & (1 << i)) !== 0) counter[MARKER_KEYS[i]] += 1;
    }
  }

  function markerMaskToFlags(mask) {
    const flags = {};
    for (let i = 0; i < MARKER_KEYS.length; i += 1) {
      flags[MARKER_KEYS[i]] = (mask & (1 << i)) !== 0;
    }
    return flags;
  }

  function recordEdge(map, producer, consumer) {
    const key = producer + '\u0000' + consumer;
    let edge = map.get(key);
    if (!edge) {
      if (map.size >= MAX_EDGE_ENTRIES) {
        edgeOverflow += 1;
        return;
      }
      edge = { producer: producer, consumer: consumer, count: 0 };
      map.set(key, edge);
    }
    edge.count += 1;
  }

  function bucketForLength(length) {
    if (length < 64 * 1024) return 'ge16k_lt64k';
    if (length < 256 * 1024) return 'ge64k_lt256k';
    if (length < 1024 * 1024) return 'ge256k_lt1m';
    return 'ge1m';
  }

  function observeLargeOutput(opName, stats, str) {
    stats.large_string_outputs += 1;
    stats.large_output_bytes += str.length;
    stats.large_output_buckets[bucketForLength(str.length)] += 1;

    const caller = classifyCaller();
    if (hasOwn.call(stats.callers, caller)) stats.callers[caller] += 1;
    else stats.callers.unknown += 1;

    const mask = markerMask(str);
    incrementMarkersFromMask(stats.markers, mask);

    const hex = computeStringDigest(str);
    if (!hex) {
      stats.errors += 1;
      return;
    }
    const key = str.length + ':' + hex;
    const existing = digestIndex.get(key);
    if (existing) {
      stats.repeat_digest_outputs += 1;
      for (const producer in existing.ops) {
        if (!hasOwn.call(existing.ops, producer)) continue;
        const producerStats = ops.get(producer);
        if (producerStats) producerStats.output_reobserved_as_output += 1;
      }
      existing.count += 1;
      existing.ops[opName] = (existing.ops[opName] || 0) + 1;
      existing.mask |= mask;
      existing.last_caller = caller;
    } else if (digestIndex.size < MAX_DIGEST_ENTRIES) {
      const record = {
        length: str.length,
        digest: hex,
        count: 1,
        ops: {},
        mask: mask,
        first_op: opName,
        first_caller: caller,
        input_uses: 0,
        input_ops: {},
      };
      record.ops[opName] = 1;
      digestIndex.set(key, record);
    } else {
      digestOverflow += 1;
    }
  }

  function observeLargeStringInput(opName, stats, str) {
    stats.large_input_calls += 1;
    stats.large_input_bytes += str.length;

    const mask = markerMask(str);
    incrementMarkersFromMask(stats.markers_input, mask);

    const hex = computeStringDigest(str);
    if (!hex) {
      stats.errors += 1;
      return;
    }
    const existing = digestIndex.get(str.length + ':' + hex);
    if (!existing) return;

    stats.string_input_reobserved += 1;
    existing.input_uses += 1;
    existing.input_ops[opName] = (existing.input_ops[opName] || 0) + 1;
    for (const producer in existing.ops) {
      if (!hasOwn.call(existing.ops, producer)) continue;
      const producerStats = ops.get(producer);
      if (producerStats) producerStats.output_reused_as_input += 1;
      recordEdge(stringEdges, producer, opName);
    }
  }

  function observeBinaryOutput(opName, stats, length, hex) {
    const key = length + ':' + hex;
    const existing = binaryIndex.get(key);
    if (existing) {
      existing.count += 1;
      existing.ops[opName] = (existing.ops[opName] || 0) + 1;
      return;
    }
    if (binaryIndex.size >= MAX_BINARY_ENTRIES) {
      binaryOverflow += 1;
      return;
    }
    const record = {
      length: length,
      digest: hex,
      count: 1,
      ops: {},
      first_op: opName,
    };
    record.ops[opName] = 1;
    binaryIndex.set(key, record);
  }

  function observeBinaryInput(opName, stats, length, hex) {
    const existing = binaryIndex.get(length + ':' + hex);
    if (!existing) return;
    stats.binary_roundtrip_hits += 1;
    for (const producer in existing.ops) {
      if (!hasOwn.call(existing.ops, producer)) continue;
      recordEdge(binaryEdges, producer, opName);
    }
  }

  function observeCall(spec, thisValue, args, result) {
    const stats = ops.get(spec.name);
    if (!stats) return;
    stats.calls += 1;

    if (typeof result === 'string') {
      stats.string_outputs += 1;
      if (result.length >= THRESHOLD) {
        if (spec.method && typeof thisValue === 'string') {
          stats.large_outputs_primitive_string_this += 1;
        }
        let simpleArgs = true;
        for (let i = 0; i < args.length; i += 1) {
          const arg = args[i];
          if (
            arg !== undefined &&
            !(typeof arg === 'number' && Number.isInteger(arg))
          ) {
            simpleArgs = false;
            break;
          }
        }
        if (simpleArgs) {
          stats.large_outputs_args_undefined_or_integer += 1;
        }
        observeLargeOutput(spec.name, stats, result);
      }
    } else if (
      spec.mode === 'birthArray' &&
      Array.isArray(result)
    ) {
      const limit =
        result.length < MAX_SPLIT_ELEMENTS
          ? result.length
          : MAX_SPLIT_ELEMENTS;
      let elements = 0;
      let elementBytes = 0;
      for (let i = 0; i < limit; i += 1) {
        const element = result[i];
        if (typeof element === 'string' && element.length >= THRESHOLD) {
          elements += 1;
          elementBytes += element.length;
        }
      }
      stats.large_output_elements += elements;
      stats.large_output_element_bytes += elementBytes;
      if (result.length > limit) stats.split_element_scan_truncated += 1;
    }

    if (spec.stringInputThis) {
      if (typeof thisValue === 'string' && thisValue.length >= THRESHOLD) {
        stats.large_input_calls += 1;
        stats.large_input_bytes += thisValue.length;
      }
    }

    if (spec.consumeStringArg0 && args.length > 0) {
      const first = args[0];
      if (typeof first === 'string' && first.length >= THRESHOLD) {
        observeLargeStringInput(spec.name, stats, first);
      }
    }

    if (spec.byteInput) {
      const input =
        spec.byteInput === 'this'
          ? thisValue
          : args.length > 0
            ? args[0]
            : null;
      const byteLength = viewByteLength(input);
      if (byteLength >= THRESHOLD) {
        stats.large_binary_input_calls += 1;
        stats.large_binary_input_bytes += byteLength;
        const hex = computeBinaryDigest(input);
        if (hex) observeBinaryInput(spec.name, stats, byteLength, hex);
        else stats.errors += 1;
      }
    }

    if (spec.byteOutput) {
      const byteLength = viewByteLength(result);
      if (byteLength >= THRESHOLD) {
        stats.large_binary_outputs += 1;
        stats.large_binary_output_bytes += byteLength;
        const hex = computeBinaryDigest(result);
        if (hex) observeBinaryOutput(spec.name, stats, byteLength, hex);
        else stats.errors += 1;
      }
    }
  }

  function makeWrapper(spec, original) {
    const wrapper = {
      [spec.key]() {
        const result = reflectApply(original, this, arguments);
        try {
          if (!busy) {
            busy = true;
            try {
              observeCall(spec, this, arguments, result);
            } finally {
              busy = false;
            }
          }
        } catch {
          // Observation must never alter application behavior.
        }
        return result;
      },
    }[spec.key];
    try {
      defineProperty(wrapper, 'name', {
        value: original.name,
        configurable: true,
      });
    } catch {
      // Not observable through normal calls.
    }
    try {
      defineProperty(wrapper, 'length', {
        value: original.length,
        configurable: true,
      });
    } catch {
      // Not observable through normal calls.
    }
    return wrapper;
  }

  const wrappedOps = [];
  const failedOps = [];
  for (let i = 0; i < OP_SPECS.length; i += 1) {
    const spec = OP_SPECS[i];
    try {
      const target = spec.target();
      if (!target) {
        failedOps.push(spec.name);
        continue;
      }
      const descriptor = getOwnPropertyDescriptor(target, spec.key);
      if (
        !descriptor ||
        !hasOwn.call(descriptor, 'value') ||
        descriptor.configurable === false ||
        descriptor.writable === false ||
        typeof descriptor.value !== 'function'
      ) {
        failedOps.push(spec.name);
        continue;
      }
      const original = descriptor.value;
      const wrapper = makeWrapper(spec, original);
      defineProperty(target, spec.key, {
        value: wrapper,
        writable: descriptor.writable,
        enumerable: descriptor.enumerable,
        configurable: descriptor.configurable,
      });
      wrappedOps.push(spec.name);
    } catch {
      failedOps.push(spec.name);
    }
  }

  function retentionPotential(stats) {
    const markerTotal =
      stats.markers.generated_code +
      stats.markers.fence +
      stats.markers.end_marker +
      stats.markers.prompt_marker;
    const reuse =
      stats.output_reused_as_input > 0 ||
      stats.output_reobserved_as_output > 0 ||
      stats.repeat_digest_outputs > 0;
    if (reuse && markerTotal > 0) return 'high';
    if (reuse || markerTotal > 0) return 'medium';
    return 'low';
  }

  function sortedEdges(map, filter) {
    const list = [];
    for (const edge of map.values()) {
      if (filter && !filter(edge)) continue;
      list.push(edge);
    }
    list.sort(function (a, b) {
      if (b.count !== a.count) return b.count - a.count;
      if (a.producer !== b.producer) return a.producer < b.producer ? -1 : 1;
      return a.consumer < b.consumer ? -1 : a.consumer > b.consumer ? 1 : 0;
    });
    const out = [];
    const limit = list.length < MAX_REPORT_EDGES ? list.length : MAX_REPORT_EDGES;
    for (let i = 0; i < limit; i += 1) {
      out.push({
        producer: list[i].producer,
        consumer: list[i].consumer,
        count: list[i].count,
      });
    }
    return out;
  }

  function isByteConsumer(name) {
    return (
      name === 'Buffer.from' ||
      name === 'Buffer.byteLength' ||
      name === 'TextEncoder.prototype.encode'
    );
  }

  function buildReport() {
    const operations = {};
    const totals = {
      calls: 0,
      string_outputs: 0,
      large_string_outputs: 0,
      large_output_bytes: 0,
      large_output_elements: 0,
      large_input_calls: 0,
      large_input_bytes: 0,
      string_input_reobserved: 0,
      large_binary_outputs: 0,
      large_binary_output_bytes: 0,
      large_binary_input_calls: 0,
      large_binary_input_bytes: 0,
      binary_roundtrip_hits: 0,
      app_js_large_outputs: 0,
      runtime_large_outputs: 0,
      dependencies_large_outputs: 0,
      other_large_outputs: 0,
      unknown_large_outputs: 0,
      not_collected_large_outputs: 0,
      generated_code_marker_outputs: 0,
      fence_marker_outputs: 0,
      end_marker_outputs: 0,
      prompt_marker_outputs: 0,
      repeat_digest_outputs: 0,
      output_reused_as_input: 0,
      output_reobserved_as_output: 0,
    };
    for (const [name, stats] of ops) {
      const entry = {
        calls: stats.calls,
        string_outputs: stats.string_outputs,
        large_string_outputs: stats.large_string_outputs,
        large_output_bytes: stats.large_output_bytes,
        large_outputs_primitive_string_this:
          stats.large_outputs_primitive_string_this,
        large_outputs_args_undefined_or_integer:
          stats.large_outputs_args_undefined_or_integer,
        large_output_buckets: stats.large_output_buckets,
        large_output_elements: stats.large_output_elements,
        large_output_element_bytes: stats.large_output_element_bytes,
        split_element_scan_truncated: stats.split_element_scan_truncated,
        callers: stats.callers,
        markers: stats.markers,
        repeat_digest_outputs: stats.repeat_digest_outputs,
        output_reobserved_as_output: stats.output_reobserved_as_output,
        output_reused_as_input: stats.output_reused_as_input,
        large_input_calls: stats.large_input_calls,
        large_input_bytes: stats.large_input_bytes,
        string_input_reobserved: stats.string_input_reobserved,
        markers_input: stats.markers_input,
        large_binary_outputs: stats.large_binary_outputs,
        large_binary_output_bytes: stats.large_binary_output_bytes,
        large_binary_input_calls: stats.large_binary_input_calls,
        large_binary_input_bytes: stats.large_binary_input_bytes,
        binary_roundtrip_hits: stats.binary_roundtrip_hits,
        errors: stats.errors,
        retention_potential: retentionPotential(stats),
      };
      operations[name] = entry;
      totals.calls += stats.calls;
      totals.string_outputs += stats.string_outputs;
      totals.large_string_outputs += stats.large_string_outputs;
      totals.large_output_bytes += stats.large_output_bytes;
      totals.large_output_elements += stats.large_output_elements;
      totals.large_input_calls += stats.large_input_calls;
      totals.large_input_bytes += stats.large_input_bytes;
      totals.string_input_reobserved += stats.string_input_reobserved;
      totals.large_binary_outputs += stats.large_binary_outputs;
      totals.large_binary_output_bytes += stats.large_binary_output_bytes;
      totals.large_binary_input_calls += stats.large_binary_input_calls;
      totals.large_binary_input_bytes += stats.large_binary_input_bytes;
      totals.binary_roundtrip_hits += stats.binary_roundtrip_hits;
      totals.app_js_large_outputs += stats.callers.app_js;
      totals.runtime_large_outputs += stats.callers.runtime;
      totals.dependencies_large_outputs += stats.callers.dependencies;
      totals.other_large_outputs += stats.callers.other;
      totals.unknown_large_outputs += stats.callers.unknown;
      totals.not_collected_large_outputs += stats.callers.not_collected;
      totals.generated_code_marker_outputs += stats.markers.generated_code;
      totals.fence_marker_outputs += stats.markers.fence;
      totals.end_marker_outputs += stats.markers.end_marker;
      totals.prompt_marker_outputs += stats.markers.prompt_marker;
      totals.repeat_digest_outputs += stats.repeat_digest_outputs;
      totals.output_reused_as_input += stats.output_reused_as_input;
      totals.output_reobserved_as_output += stats.output_reobserved_as_output;
    }

    const repeatGroups = [];
    for (const record of digestIndex.values()) {
      if (record.count <= 1 && record.input_uses === 0) continue;
      repeatGroups.push({
        digest: record.digest,
        length: record.length,
        output_count: record.count,
        ops: record.ops,
        markers: markerMaskToFlags(record.mask),
        input_uses: record.input_uses,
        input_ops: record.input_ops,
        first_op: record.first_op,
        first_caller: record.first_caller,
      });
    }
    repeatGroups.sort(function (a, b) {
      if (b.output_count !== a.output_count) {
        return b.output_count - a.output_count;
      }
      if (b.length !== a.length) return b.length - a.length;
      return a.digest < b.digest ? -1 : a.digest > b.digest ? 1 : 0;
    });
    const repeatLimit =
      repeatGroups.length < MAX_REPEAT_GROUPS
        ? repeatGroups.length
        : MAX_REPEAT_GROUPS;

    const sums = {
      calls: 0,
      string_outputs: 0,
      large_string_outputs: 0,
      large_output_bytes: 0,
      large_input_calls: 0,
      large_input_bytes: 0,
      string_input_reobserved: 0,
      large_binary_outputs: 0,
      large_binary_input_calls: 0,
      binary_roundtrip_hits: 0,
    };
    void sums;
    const movement = {
      string_digest_matches_as_input: 0,
      binary_digest_matches_as_input: 0,
      string_input_reobserved: 0,
      binary_roundtrip_hits: 0,
    };
    for (const stats of ops.values()) {
      movement.string_input_reobserved += stats.string_input_reobserved;
      movement.binary_roundtrip_hits += stats.binary_roundtrip_hits;
    }
    for (const edge of stringEdges.values()) {
      movement.string_digest_matches_as_input += edge.count;
    }
    for (const edge of binaryEdges.values()) {
      movement.binary_digest_matches_as_input += edge.count;
    }
    void sums;

    return {
      schema: 'ozma-j12-boundaries-preload-v1',
      task: 'J12 diagnostic string-birth boundaries preload',
      app_child_detected: appChild,
      threshold_utf16_code_units: THRESHOLD,
      threshold_note: 'primitive string length >= 16384 UTF-16 code units (16 KiB ASCII)',
      caller_attribution_enabled: CALLER_CAPTURE,
      caller_attribution_available: getCallSites !== null,
      caller_keys: CALLER_KEYS,
      marker_keys: MARKER_KEYS,
      limits: {
        max_digest_entries: MAX_DIGEST_ENTRIES,
        max_binary_entries: MAX_BINARY_ENTRIES,
        max_edge_entries: MAX_EDGE_ENTRIES,
        max_repeat_groups: MAX_REPEAT_GROUPS,
        max_report_edges: MAX_REPORT_EDGES,
        max_split_elements: MAX_SPLIT_ELEMENTS,
      },
      ops_wrapped: wrappedOps,
      ops_failed: failedOps,
      operations: operations,
      totals: totals,
      repeat_digest_groups: repeatGroups.slice(0, repeatLimit),
      repeat_digest_groups_total: repeatGroups.length,
      digest_table: {
        entries: digestIndex.size,
        overflow_events: digestOverflow,
      },
      binary_digest_table: {
        entries: binaryIndex.size,
        overflow_events: binaryOverflow,
      },
      edge_overflow_events: edgeOverflow,
      byte_movement: {
        counts: movement,
        string_to_byte_edges: sortedEdges(stringEdges, function (edge) {
          return isByteConsumer(edge.consumer);
        }),
        string_to_string_edges: sortedEdges(stringEdges, function (edge) {
          return !isByteConsumer(edge.consumer);
        }),
        binary_roundtrip_edges: sortedEdges(binaryEdges),
      },
      retention_note:
        'retention_potential is a bounded signal from digest reuse/repeats and marker presence only; it is not a heap residency measurement',
      content_retained: false,
      arguments_retained: false,
      env_or_paths_retained: false,
    };
  }

  process.on('exit', function () {
    try {
      if (!OUT_PATH) return;
      busy = true;
      try {
        const report = buildReport();
        writeFileSync(OUT_PATH, jsonStringify(report) + '\n', {
          encoding: 'utf8',
        });
      } finally {
        busy = false;
      }
    } catch {
      // Never interfere with application exit.
    }
  });
})();
