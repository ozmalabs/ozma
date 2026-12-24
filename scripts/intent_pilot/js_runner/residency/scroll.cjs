'use strict';

// Single-runtime synthetic scroll probe for J7-J9.
// mode=eager: materialize the full 650-turn history as JS strings, then scroll.
// mode=lazy : mmap the session_store transcript and copy only one bounded
//             viewport at a time through the unmodified Node-API addon.
// Markers written to stdout let the parent sampler attribute PSS/RSS samples.

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

function parseArgs(argv) {
  const options = {
    mode: '',
    input: '',
    transcript: '',
    addon: '',
    viewportSize: 12,
    viewports: 12,
    passes: 2,
    idleMs: 300,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--mode') options.mode = argv[++i];
    else if (arg === '--input') options.input = argv[++i];
    else if (arg === '--transcript') options.transcript = argv[++i];
    else if (arg === '--addon') options.addon = argv[++i];
    else if (arg === '--viewport-size') options.viewportSize = Number(argv[++i]);
    else if (arg === '--viewports') options.viewports = Number(argv[++i]);
    else if (arg === '--passes') options.passes = Number(argv[++i]);
    else if (arg === '--idle-ms') options.idleMs = Number(argv[++i]);
    else throw new Error(`unknown argument ${arg}`);
  }
  if (options.mode !== 'eager' && options.mode !== 'lazy') {
    throw new Error('--mode must be eager or lazy');
  }
  if (!Number.isInteger(options.viewportSize) || options.viewportSize <= 0) {
    throw new Error('invalid --viewport-size');
  }
  if (!Number.isInteger(options.viewports) || options.viewports <= 0) {
    throw new Error('invalid --viewports');
  }
  if (!Number.isInteger(options.passes) || options.passes <= 0) {
    throw new Error('invalid --passes');
  }
  return options;
}

function parseField(text, name) {
  const match = new RegExp(`^${name}:\\s+(\\d+)\\s+kB$`, 'm').exec(text);
  if (!match) throw new Error(`missing ${name} in /proc`);
  return Number(match[1]);
}

function selfMemory() {
  const smaps = fs.readFileSync('/proc/self/smaps_rollup', 'utf8');
  const status = fs.readFileSync('/proc/self/status', 'utf8');
  return {
    pss_kb: parseField(smaps, 'Pss'),
    rss_kb: parseField(smaps, 'Rss'),
    pss_anon_kb: parseField(smaps, 'Pss_Anon'),
    pss_file_kb: parseField(smaps, 'Pss_File'),
    rss_anon_kb: parseField(status, 'RssAnon'),
    rss_file_kb: parseField(status, 'RssFile'),
    rss_hwm_kb: parseField(status, 'VmHWM'),
  };
}

function writeLine(streamFd, value) {
  fs.writeSync(streamFd, JSON.stringify(value) + '\n');
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function loadJsonlHistory(inputPath) {
  const fd = fs.openSync(inputPath, 'r');
  const chunk = Buffer.allocUnsafe(1024 * 1024);
  const history = [];
  let pending = '';
  try {
    for (;;) {
      const read = fs.readSync(fd, chunk, 0, chunk.length, null);
      if (read === 0) break;
      pending += chunk.toString('utf8', 0, read);
      let newline;
      while ((newline = pending.indexOf('\n')) >= 0) {
        const line = pending.slice(0, newline);
        pending = pending.slice(newline + 1);
        if (line.length > 0) history.push(JSON.parse(line).text);
      }
    }
    if (pending.trim().length > 0) history.push(JSON.parse(pending).text);
  } finally {
    fs.closeSync(fd);
  }
  return history;
}

function countNewlines(text) {
  let count = 0;
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10) count++;
  }
  return count;
}

function validateAndDigest(text, index, digest) {
  if (typeof text !== 'string') {
    throw new Error(`turn ${index} is not a string`);
  }
  if (text.charCodeAt(text.length - 1) !== 10) {
    throw new Error(`turn ${index} is not newline terminated`);
  }
  if (countNewlines(text) !== 1000) {
    throw new Error(`turn ${index} does not have exactly 1000 lines`);
  }
  const marker = `// turn ${String(index).padStart(4, '0')} synthetic 1000-line code unit`;
  if (!text.startsWith(marker)) {
    throw new Error(`turn ${index} marker mismatch`);
  }
  digest.update(`${index}:${text.length}\n`);
  digest.update(text);
}

function median(values) {
  if (values.length === 0) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 0
    ? (sorted[mid - 1] + sorted[mid]) / 2
    : sorted[mid];
}

function percentile(values, p) {
  if (values.length === 0) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const index = Math.min(sorted.length - 1, Math.ceil((p / 100) * sorted.length) - 1);
  return sorted[index];
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  if (options.mode === 'eager' && !options.input) throw new Error('missing --input');
  if (options.mode === 'lazy' && (!options.transcript || !options.addon)) {
    throw new Error('missing --transcript or --addon');
  }

  let phase = 'startup';
  let handle = null;
  const result = {
    event: 'result',
    mode: options.mode,
    runtime: process.versions.bun
      ? { name: 'bun', version: process.versions.bun }
      : { name: 'node', version: process.versions.node, v8: process.versions.v8 },
    exec_argv: process.execArgv,
    options: {
      viewport_size: options.viewportSize,
      viewport_count: options.viewports,
      passes: options.passes,
    },
    self_memory: {},
  };

  writeLine(1, { event: 'phase', phase: 'baseline' });
  result.self_memory.baseline = selfMemory();
  await sleep(options.idleMs);

  let history = null;
  let addon = null;
  let recordCount = 0;
  const loadStart = performance.now();

  writeLine(1, { event: 'phase', phase: options.mode === 'eager' ? 'load' : 'open' });
  if (options.mode === 'eager') {
    history = loadJsonlHistory(options.input);
    recordCount = history.length;
    result.load_or_open_ms = performance.now() - loadStart;
  } else {
    addon = require(path.resolve(options.addon));
    for (const name of ['open', 'read', 'count', 'stats', 'close']) {
      if (typeof addon[name] !== 'function') {
        throw new Error(`session_store addon missing ${name}`);
      }
    }
    handle = addon.open(options.transcript);
    recordCount = addon.count(handle);
    result.stats = JSON.parse(addon.stats(handle));
    result.load_or_open_ms = performance.now() - loadStart;
  }
  if (recordCount !== 650) {
    throw new Error(`expected 650 turns, got ${recordCount}`);
  }
  let fullPayloadBytes;
  if (options.mode === 'eager') {
    fullPayloadBytes = 0;
    for (const text of history) fullPayloadBytes += Buffer.byteLength(text);
  } else {
    fullPayloadBytes = result.stats.bytes;
  }
  result.full_payload_bytes = fullPayloadBytes;

  writeLine(1, { event: 'phase', phase: 'loaded_idle' });
  result.self_memory.loaded_idle = selfMemory();
  await sleep(options.idleMs);

  const maxStart = recordCount - options.viewportSize;
  const starts = [];
  for (let i = 0; i < options.viewports; i++) {
    starts.push(
      options.viewports === 1
        ? 0
        : Math.round((i * maxStart) / (options.viewports - 1)),
    );
  }
  result.viewport_starts = starts;
  result.viewport_size = options.viewportSize;

  let currentViewport = null;
  let addonReadCalls = 0;
  let fetchedBytes = 0;
  const viewportRecords = [];
  const fetchMsList = [];
  const viewportTotalMsList = [];
  const overallDigest = crypto.createHash('sha256');
  let totalFetchMs = 0;
  let totalProcessMs = 0;
  let boundedPeakLiveBytes = 0;

  writeLine(1, { event: 'phase', phase: 'scroll' });
  const scrollStart = performance.now();
  for (let pass = 0; pass < options.passes; pass++) {
    for (let v = 0; v < starts.length; v++) {
      const start = starts[v];
      const fetchStart = performance.now();
      let viewport;
      if (options.mode === 'eager') {
        viewport = history.slice(start, start + options.viewportSize);
      } else {
        viewport = new Array(options.viewportSize);
        for (let k = 0; k < options.viewportSize; k++) {
          viewport[k] = addon.read(handle, start + k);
          addonReadCalls++;
        }
      }
      const fetchEnd = performance.now();
      const viewportDigest = crypto.createHash('sha256');
      let viewportBytes = 0;
      for (let k = 0; k < options.viewportSize; k++) {
        const index = start + k;
        const text = viewport[k];
        validateAndDigest(text, index, viewportDigest);
        viewportBytes += Buffer.byteLength(text);
      }
      const digest = viewportDigest.digest('hex');
      overallDigest.update(digest);
      const processEnd = performance.now();

      currentViewport = viewport;
      fetchedBytes += viewportBytes;
      if (viewportBytes > boundedPeakLiveBytes) boundedPeakLiveBytes = viewportBytes;
      const fetchMs = fetchEnd - fetchStart;
      const processMs = processEnd - fetchEnd;
      const totalMs = processEnd - fetchStart;
      totalFetchMs += fetchMs;
      totalProcessMs += processMs;
      fetchMsList.push(fetchMs);
      viewportTotalMsList.push(totalMs);
      viewportRecords.push({
        pass,
        start,
        messages: options.viewportSize,
        bytes: viewportBytes,
        fetch_ms: Number(fetchMs.toFixed(4)),
        total_ms: Number(totalMs.toFixed(4)),
        digest,
      });
    }
  }
  const scrollMs = performance.now() - scrollStart;
  // Keep the final bounded viewport live across the idle sample, as a UI would.
  result.retained_viewport_messages = currentViewport ? currentViewport.length : 0;
  if (currentViewport) {
    result.retained_viewport_bytes = currentViewport.reduce(
      (sum, text) => sum + Buffer.byteLength(text),
      0,
    );
  }

  writeLine(1, { event: 'phase', phase: 'scrolled_idle' });
  result.self_memory.scrolled_idle = selfMemory();
  await sleep(options.idleMs);

  result.scroll = {
    passes: options.passes,
    viewport_size: options.viewportSize,
    viewport_starts: starts,
    viewports_total: options.passes * starts.length,
    messages_materialized: options.passes * starts.length * options.viewportSize,
    addon_read_calls: addonReadCalls,
    bytes_materialized_scroll: fetchedBytes,
    max_viewport_bytes: boundedPeakLiveBytes,
    wall_ms: Number(scrollMs.toFixed(3)),
    fetch_ms_total: Number(totalFetchMs.toFixed(3)),
    process_ms_total: Number(totalProcessMs.toFixed(3)),
    fetch_ms_median: Number(median(fetchMsList).toFixed(4)),
    fetch_ms_p95: Number(percentile(fetchMsList, 95).toFixed(4)),
    fetch_ms_max: Number(Math.max(...fetchMsList).toFixed(4)),
    viewport_total_ms_median: Number(median(viewportTotalMsList).toFixed(4)),
    viewport_total_ms_p95: Number(percentile(viewportTotalMsList, 95).toFixed(4)),
    viewport_total_ms_max: Number(Math.max(...viewportTotalMsList).toFixed(4)),
    us_per_message_fetch: Number(
      ((totalFetchMs * 1000) / (options.passes * starts.length * options.viewportSize)).toFixed(2),
    ),
    us_per_message_total: Number(
      (((totalFetchMs + totalProcessMs) * 1000) /
        (options.passes * starts.length * options.viewportSize)).toFixed(2),
    ),
    overall_viewport_digest: overallDigest.digest('hex'),
    viewport_records: viewportRecords,
    checks: {
      all_messages_1000_lines: true,
      all_markers_matched: true,
      bounded_reads_only:
        options.mode === 'eager' ||
        addonReadCalls === options.passes * starts.length * options.viewportSize,
      per_viewport_bytes_below_full_payload:
        boundedPeakLiveBytes * 2 < fullPayloadBytes,
    },
  };

  result.self_memory.finish = selfMemory();
  writeLine(1, { event: 'phase', phase: 'finish' });
  if (options.mode === 'lazy') {
    addon.close(handle);
    handle = null;
  }
  result.checks = {
    record_count_650: true,
    retained_viewport_bounded:
      result.retained_viewport_messages === options.viewportSize &&
      result.retained_viewport_bytes < result.scroll.max_viewport_bytes + 1,
  };
  writeLine(1, result);
}

main().catch((error) => {
  fs.writeSync(2, (error && error.stack ? error.stack : String(error)) + '\n');
  process.exitCode = 1;
});
