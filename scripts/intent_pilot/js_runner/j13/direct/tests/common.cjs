'use strict';

const fs = require('fs');
const path = require('path');

const ROOT = path.resolve(__dirname, '..');
const ADDON_PATH = path.join(ROOT, 'direct.node');

function loadAddon() {
  return require(ADDON_PATH);
}

function parseStats(text) {
  return JSON.parse(text);
}

function codeUnitsEqual(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a.charCodeAt(i) !== b.charCodeAt(i)) return false;
  }
  return true;
}

function smapsRollup() {
  const text = fs.readFileSync('/proc/self/smaps_rollup', 'utf8');
  const result = {};
  for (const line of text.split('\n')) {
    const match = /^([A-Za-z0-9_]+):\s+(\d+)\s+kB$/.exec(line);
    if (match) result[match[1]] = Number(match[2]);
  }
  return result;
}

function memorySample() {
  const smaps = smapsRollup();
  const usage = process.memoryUsage();
  const v8 = require('v8');
  const heap = v8.getHeapStatistics();
  return {
    pss_kib: smaps.Pss || 0,
    rss_kib: smaps.Rss || 0,
    pss_anon_kib: smaps.Pss_Anon || 0,
    pss_file_kib: smaps.Pss_File || 0,
    pss_shmem_kib: smaps.Pss_Shmem || 0,
    anonymous_kib: smaps.Anonymous || 0,
    heap_used_bytes: usage.heapUsed,
    heap_total_bytes: usage.heapTotal,
    rss_bytes: usage.rss,
    external_bytes: usage.external,
    array_buffers_bytes: usage.arrayBuffers,
    v8_heap_used_bytes: heap.used_heap_size,
    v8_external_bytes: heap.external_memory,
  };
}

function writeJsonIfRequested(argv, payload) {
  const index = argv.indexOf('--out');
  if (index < 0) return;
  const destination = argv[index + 1];
  if (!destination) throw new Error('--out requires a path');
  fs.mkdirSync(path.dirname(destination), { recursive: true });
  const temporary = `${destination}.tmp-${process.pid}`;
  fs.writeFileSync(temporary, `${JSON.stringify(payload, null, 2)}\n`, {
    mode: 0o600,
  });
  fs.renameSync(temporary, destination);
}

async function forceGc(passes = 4) {
  if (typeof global.gc !== 'function') {
    throw new Error('tests require --expose-gc');
  }
  for (let i = 0; i < passes; i += 1) {
    global.gc();
    await new Promise((resolve) => setImmediate(resolve));
  }
}

async function waitForStats(predicate, addon, description, attempts = 80) {
  for (let attempt = 0; attempt < attempts; attempt += 1) {
    await forceGc(2);
    const stats = parseStats(addon.stats());
    if (predicate(stats)) return stats;
  }
  const finalStats = parseStats(addon.stats());
  if (!predicate(finalStats)) {
    throw new Error(`stats condition not reached: ${description}`);
  }
  return finalStats;
}

module.exports = {
  ROOT,
  ADDON_PATH,
  loadAddon,
  parseStats,
  codeUnitsEqual,
  smapsRollup,
  memorySample,
  writeJsonIfRequested,
  forceGc,
  waitForStats,
};
