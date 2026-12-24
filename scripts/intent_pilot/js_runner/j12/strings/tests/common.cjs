'use strict';

const fs = require('fs');
const path = require('path');

const ROOT = path.resolve(__dirname, '..');
const ADDON_PATH = path.join(ROOT, 'strings.node');
const DEFAULT_TMP = '/tmp/opencode';

function loadAddon() {
  return require(ADDON_PATH);
}

function makePrivateDir(base) {
  const parent = base || process.env.OZMA_J12_TMP || DEFAULT_TMP;
  fs.mkdirSync(parent, { recursive: true });
  const dir = fs.mkdtempSync(path.join(parent, 'ozma-j12-strings-'));
  fs.chmodSync(dir, 0o700);
  return dir;
}

function unitsToBuffer(units) {
  const buffer = Buffer.allocUnsafe(units.length * 2);
  for (let i = 0; i < units.length; i += 1) {
    buffer.writeUInt16LE(units[i] & 0xffff, i * 2);
  }
  return buffer;
}

function writeBacking(filePath, units, mode = 0o400) {
  const buffer = unitsToBuffer(units);
  fs.writeFileSync(filePath, buffer, { mode });
  fs.chmodSync(filePath, mode);
  return buffer.length;
}

function stockFromUnits(units) {
  let result = '';
  const chunk = 4096;
  for (let i = 0; i < units.length; i += chunk) {
    result += String.fromCharCode.apply(null, units.slice(i, i + chunk));
  }
  return result;
}

function readUnitsFile(filePath) {
  const buffer = fs.readFileSync(filePath);
  const units = new Array(buffer.length / 2);
  for (let i = 0; i < units.length; i += 1) {
    units[i] = buffer.readUInt16LE(i * 2);
  }
  return units;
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
  const heap = process.getBuiltinModule
    ? process.getBuiltinModule('v8').getHeapStatistics()
    : require('v8').getHeapStatistics();
  return {
    pss_kib: smaps.Pss || 0,
    rss_kib: smaps.Rss || 0,
    pss_anon_kib: smaps.Pss_Anon || 0,
    pss_file_kib: smaps.Pss_File || 0,
    pss_shmem_kib: smaps.Pss_Shmem || 0,
    anonymous_kib: smaps.Anonymous || 0,
    shared_clean_kib: smaps.Shared_Clean || 0,
    private_dirty_kib: smaps.Private_Dirty || 0,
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
  fs.writeFileSync(temporary, `${JSON.stringify(payload, null, 2)}\n`, { mode: 0o600 });
  fs.renameSync(temporary, destination);
}

async function forceGc(passes = 6) {
  if (typeof global.gc !== 'function') {
    throw new Error('tests require --expose-gc');
  }
  for (let i = 0; i < passes; i += 1) {
    global.gc();
    await new Promise((resolve) => setImmediate(resolve));
  }
}

module.exports = {
  ROOT,
  ADDON_PATH,
  loadAddon,
  makePrivateDir,
  unitsToBuffer,
  writeBacking,
  stockFromUnits,
  readUnitsFile,
  parseStats,
  codeUnitsEqual,
  smapsRollup,
  memorySample,
  writeJsonIfRequested,
  forceGc,
};
