'use strict';

const fs = require('fs');
const path = require('path');

const ROOT = __dirname;
const COPY_ADDON_PATH = path.join(ROOT, 'copy.node');
const EXTERNAL_ADDON_PATH = path.join(ROOT, '..', 'direct.node');

function loadCopyAddon() {
  return require(COPY_ADDON_PATH);
}

function loadExternalAddon() {
  return require(EXTERNAL_ADDON_PATH);
}

function parseStats(text) {
  return JSON.parse(text);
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
  const heap = require('v8').getHeapStatistics();
  return {
    pss_kib: smaps.Pss || 0,
    rss_kib: smaps.Rss || 0,
    pss_anon_kib: smaps.Pss_Anon || 0,
    pss_file_kib: smaps.Pss_File || 0,
    pss_shmem_kib: smaps.Pss_Shmem || 0,
    heap_used_bytes: usage.heapUsed,
    heap_total_bytes: usage.heapTotal,
    rss_bytes: usage.rss,
    external_bytes: usage.external,
    v8_heap_used_bytes: heap.used_heap_size,
  };
}

function makePeak(base) {
  const peak = {};
  for (const key of Object.keys(base)) peak[key] = base[key];
  return peak;
}

function updatePeak(peak, sample) {
  for (const key of Object.keys(peak)) {
    if (typeof sample[key] === 'number' && sample[key] > peak[key]) peak[key] = sample[key];
  }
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

async function forceGc(passes = 4) {
  if (typeof global.gc !== 'function') throw new Error('--expose-gc required');
  for (let i = 0; i < passes; i += 1) {
    global.gc();
    await new Promise((resolve) => setImmediate(resolve));
  }
}

function decimalDigits(value) {
  return String(value).length;
}

function expectedLength(turn, lines) {
  const lineMid = ' = {name:"sample", count:'.length;
  const lineHead = 'const record_'.length;
  let total = 6 + 12 + 4;
  const turnDigits = decimalDigits(turn);
  for (let j = 0; j < lines; j += 1) {
    total += lineHead + turnDigits + 1 + decimalDigits(j) + lineMid + decimalDigits(j * 13) + 3;
  }
  return total;
}

function stockBufferReply(turn, lines, buffer) {
  let offset = 0;
  const writeLiteral = (text) => {
    offset += buffer.write(text, offset, 'latin1');
  };
  const writeNumber = (value) => {
    offset += buffer.write(String(value), offset, 'latin1');
  };
  writeLiteral('```ts\n');
  for (let j = 0; j < lines; j += 1) {
    writeLiteral('const record_');
    writeNumber(turn);
    writeLiteral('_');
    writeNumber(j);
    writeLiteral(' = {name:"sample", count:');
    writeNumber(j * 13);
    writeLiteral('};\n');
  }
  writeLiteral('```\nENDREPLY');
  writeLiteral(String(turn).padStart(4, '0'));
  return buffer.toString('latin1', 0, offset);
}

function stockJoinReply(turn, lines) {
  const parts = new Array(lines);
  for (let j = 0; j < lines; j += 1) {
    parts[j] = `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  return `\`\`\`ts\n${parts.join('')}\`\`\`\nENDREPLY${String(turn).padStart(4, '0')}`;
}

module.exports = {
  ROOT,
  COPY_ADDON_PATH,
  EXTERNAL_ADDON_PATH,
  loadCopyAddon,
  loadExternalAddon,
  parseStats,
  memorySample,
  makePeak,
  updatePeak,
  writeJsonIfRequested,
  forceGc,
  expectedLength,
  stockBufferReply,
  stockJoinReply,
};
