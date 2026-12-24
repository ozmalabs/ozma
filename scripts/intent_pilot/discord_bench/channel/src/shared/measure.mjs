// Process memory (RSS/heap from process.memoryUsage + PSS from /proc/self/smaps_rollup)
// and timing helpers. Used by run_host.mjs (always launched with --expose-gc).
import fs from 'node:fs';

export function forceGc() {
  let ran = false;
  if (typeof globalThis.gc === 'function') {
    globalThis.gc();
    globalThis.gc();
    ran = true;
  } else if (typeof Bun !== 'undefined' && Bun && typeof Bun.gc === 'function') {
    Bun.gc(true);
    Bun.gc(true);
    ran = true;
  }
  return ran;
}

function readSmapsRollup() {
  const out = { pssKiB: null, privateDirtyKiB: null, anonymousKiB: null, swapKiB: null, rssKiB: null };
  try {
    const text = fs.readFileSync('/proc/self/smaps_rollup', 'utf8');
    for (const line of text.split('\n')) {
      const m = /^([A-Za-z_]+):\s+(\d+)\s+kB/.exec(line);
      if (!m) continue;
      const kb = Number(m[2]);
      if (m[1] === 'Pss') out.pssKiB = kb;
      else if (m[1] === 'Private_Dirty') out.privateDirtyKiB = kb;
      else if (m[1] === 'Anonymous') out.anonymousKiB = kb;
      else if (m[1] === 'Swap') out.swapKiB = kb;
      else if (m[1] === 'Rss') out.rssKiB = kb;
    }
  } catch (err) {
    out.error = String(err.message || err);
  }
  return out;
}

export function sampleMemory() {
  const mu = process.memoryUsage();
  const sm = readSmapsRollup();
  return {
    rssBytes: mu.rss,
    rssMiB: round3(mu.rss / 1048576),
    heapTotalBytes: mu.heapTotal,
    heapUsedBytes: mu.heapUsed,
    heapUsedMiB: round3(mu.heapUsed / 1048576),
    externalBytes: mu.external ?? 0,
    arrayBuffersBytes: mu.arrayBuffers ?? 0,
    pssKiB: sm.pssKiB,
    pssMiB: sm.pssKiB === null ? null : round3(sm.pssKiB / 1024),
    privateDirtyMiB: sm.privateDirtyKiB === null ? null : round3(sm.privateDirtyKiB / 1024),
    anonymousMiB: sm.anonymousKiB === null ? null : round3(sm.anonymousKiB / 1024),
  };
}

export function measureMemory(gc = true) {
  const gcRan = gc ? forceGc() : false;
  return { gcRan, ...sampleMemory() };
}

export function round3(n) { return Math.round(n * 1000) / 1000; }

export function nowMs() {
  return Number(process.hrtime.bigint()) / 1e6;
}

export function percentile(sorted, p) {
  if (sorted.length === 0) return null;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return sorted[idx];
}

export function summarize(samplesMs) {
  const s = samplesMs.slice().sort((a, b) => a - b);
  const sum = s.reduce((a, b) => a + b, 0);
  return {
    count: s.length,
    minMs: round3(s[0]),
    p50Ms: round3(percentile(s, 50)),
    p95Ms: round3(percentile(s, 95)),
    p99Ms: round3(percentile(s, 99)),
    maxMs: round3(s[s.length - 1]),
    meanMs: round3(sum / s.length),
    totalMs: round3(sum),
  };
}

export function runtimeInfo() {
  const isBun = typeof process.versions.bun === 'string';
  return {
    runtime: isBun ? 'bun' : 'node',
    nodeCompatVersion: process.version,
    bunVersion: process.versions.bun || null,
    v8Version: process.versions.v8 || null,
    platform: process.platform,
    arch: process.arch,
    execPath: process.execPath,
    pid: process.pid,
    gcExposed: typeof globalThis.gc === 'function' || (typeof Bun !== 'undefined' && typeof Bun.gc === 'function'),
  };
}
