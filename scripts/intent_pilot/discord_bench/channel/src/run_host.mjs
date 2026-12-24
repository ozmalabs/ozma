#!/usr/bin/env node
// Measured host process. Always launched with --expose-gc, one host variant per process:
//   node --expose-gc src/run_host.mjs --host baseline  --out results/raw/node-baseline.json
//   bun  --expose-gc src/run_host.mjs --host optimized --out results/raw/bun-optimized.json
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createHost as createBaseline } from './host_baseline.mjs';
import { createHost as createOptimized } from './host_optimized.mjs';
import { runControls } from './controls.mjs';
import { Rng } from './shared/prng.mjs';
import { sha256Hex } from './shared/metrics.mjs';
import { measureMemory, runtimeInfo, nowMs, summarize, round3 } from './shared/measure.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, '..');
const CHECKPOINTS = [100, 500, 1000, 2000, 5000];

function arg(name, fallback) {
  const i = process.argv.indexOf(name);
  return i !== -1 && i + 1 < process.argv.length ? process.argv[i + 1] : fallback;
}

const hostKind = arg('--host', 'optimized');
const iface = arg('--runtime', null);
const corpusDir = path.resolve(arg('--corpus', path.join(HERE, 'corpus', 'corpus')));
const outPath = path.resolve(arg('--out', path.join(ROOT, 'results', 'raw', `${iface || 'node'}-${hostKind}.json`)));
const workRoot = path.resolve(arg('--work', `/tmp/opencode/ozma-discord-bench/run-${iface || 'node'}-${hostKind}`));
const expectedPath = path.resolve(arg('--expected', path.join(ROOT, 'results', 'expected.json')));

function delta(mem, base) {
  return {
    pssMiB: round3(mem.pssMiB - base.pssMiB),
    rssMiB: round3(mem.rssMiB - base.rssMiB),
    heapUsedMiB: round3((mem.heapUsedBytes - base.heapUsedBytes) / 1048576),
  };
}

function runColdOpen(corpusDirOrNull) {
  const args = ['--expose-gc', path.join(HERE, 'cold_open.mjs'), '--host', hostKind, '--corpus', corpusDirOrNull, '--expected', expectedPath];
  if (hostKind === 'optimized') args.push('--data-dir', path.join(workRoot, 'data'));
  const res = spawnSync(process.execPath, args, { encoding: 'utf8', maxBuffer: 32 * 1024 * 1024, timeout: 180000 });
  if (res.error || res.status !== 0) {
    return { error: true, status: res.status, signal: res.signal || null, stderrTail: String(res.stderr || '').slice(-1500), stdoutTail: String(res.stdout || '').slice(-500), spawnError: res.error ? String(res.error.message) : null };
  }
  const lines = String(res.stdout || '').trim().split('\n');
  try {
    return JSON.parse(lines[lines.length - 1]);
  } catch (err) {
    return { error: true, parseError: err.message, stdoutTail: String(res.stdout || '').slice(-800), stderrTail: String(res.stderr || '').slice(-800) };
  }
}

async function scrollBench(host, channels, log) {
  const rng = new Rng(0x5c2011);
  const rowsChoices = [30, 36, 40];
  const colsChoices = [36, 40, 64, 72, 80, 120];
  // Warm-up (not timed).
  for (let k = 0; k < 48; k++) {
    const ci = channels[k % channels.length];
    host.renderViewport(ci.id, rng.int(ci.rows), rowsChoices[k % 3], colsChoices[k % colsChoices.length]);
  }
  const phases = {
    random: { timings: [], samples: [] },
    sequential: { timings: [], samples: [] },
    narrow: { timings: [], samples: [] },
  };
  const digestAcc = createHash('sha256');
  let seqN = 0;
  for (let k = 0; k < 480; k++) {
    const ci = channels[rng.int(channels.length)];
    const rows = rowsChoices[rng.int(3)];
    const cols = colsChoices[rng.int(colsChoices.length)];
    const scroll = rng.int(ci.rows);
    const t0 = nowMs();
    const r = host.renderViewport(ci.id, scroll, rows, cols);
    const dt = nowMs() - t0;
    phases.random.timings.push(dt);
    digestAcc.update(r.metrics.digest);
    if (k % 24 === 0) {
      phases.random.samples.push({ k, channel: ci.id, scrollLine: scroll, rows, cols, ms: round3(dt), digest: r.metrics.digest.slice(0, 16), totalRows: r.metrics.totalRows });
    }
  }
  // Sequential paging through every channel: step = viewport height (36 rows), cols alternate.
  for (let c = 0; c < channels.length; c++) {
    const ci = channels[c];
    const cols = c % 2 === 0 ? 80 : 40;
    for (let s = 0; s < ci.rows; s += 36) {
      const t0 = nowMs();
      const r = host.renderViewport(ci.id, s, 36, cols);
      const dt = nowMs() - t0;
      phases.sequential.timings.push(dt);
      digestAcc.update(r.metrics.digest);
      if (seqN % 61 === 0) phases.sequential.samples.push({ channel: ci.id, scrollLine: s, rows: 36, cols, ms: round3(dt), digest: r.metrics.digest.slice(0, 16), lastLine: r.metrics.lastLine });
      seqN++;
    }
  }
  // Narrow viewport clipping stress (wide chars / ellipsis boundaries).
  for (let k = 0; k < 120; k++) {
    const ci = channels[rng.int(channels.length)];
    const cols = [24, 28, 32][rng.int(3)];
    const rows = rowsChoices[rng.int(3)];
    const scroll = rng.int(ci.rows);
    const t0 = nowMs();
    const r = host.renderViewport(ci.id, scroll, rows, cols);
    const dt = nowMs() - t0;
    phases.narrow.timings.push(dt);
    digestAcc.update(r.metrics.digest);
    if (k % 15 === 0) phases.narrow.samples.push({ k, channel: ci.id, scrollLine: scroll, rows, cols, ms: round3(dt), clippedRows: r.metrics.clippedRows, maxRowCells: r.metrics.maxRowCells, digest: r.metrics.digest.slice(0, 16) });
  }
  const all = [];
  const byPhase = {};
  for (const name of Object.keys(phases)) {
    all.push(...phases[name].timings);
    byPhase[name] = { summary: summarize(phases[name].timings), samples: phases[name].samples };
  }
  return {
    warmupCalls: 48,
    timedCalls: all.length,
    summary: summarize(all),
    byPhase,
    timingsMs: all.map((x) => round3(x * 1000) / 1000),
    digestOfViewportDigests: digestAcc.digest('hex'),
  };
}

async function switchBench(host, channels) {
  const rng = new Rng(0x5a17c4);
  const timings = [];
  const samples = [];
  let rowsOk = true;
  let cold = 0;
  let warm = 0;
  for (let k = 0; k < 240; k++) {
    const ci = channels[rng.int(channels.length)];
    const t0 = nowMs();
    const sw = await host.switchChannel(ci.id);
    const dt = nowMs() - t0;
    timings.push(dt);
    if (sw.cold) cold++; else warm++;
    const r = host.renderViewport(ci.id, rng.int(ci.rows), 36, 80);
    if (r.metrics.totalRows !== ci.rows || sw.totalRows !== ci.rows || sw.messageCount !== ci.messages) rowsOk = false;
    if (k % 24 === 0) samples.push({ k, channel: ci.id, switchMs: round3(dt * 1000) / 1000, cold: sw.cold, indexBytes: sw.indexBytes, digest: r.metrics.digest.slice(0, 16) });
  }
  return { calls: 240, coldSwitches: cold, warmSwitches: warm, allRowsMatch: rowsOk, summary: summarize(timings), timingsMs: timings.map((x) => round3(x * 1000) / 1000), samples };
}

function checkExpected(host, expected) {
  const samples = [];
  let matched = 0;
  let failed = 0;
  const t0 = nowMs();
  for (let k = 0; k < expected.cases.length; k++) {
    const c = expected.cases[k];
    const r = host.renderViewport(c.channel, c.scrollLine, c.rows, c.cols);
    const textOk = sha256Hex(r.text) === c.textSha256;
    const metricsOk = sha256Hex(JSON.stringify(r.metrics)) === c.metricsSha256;
    if (textOk && metricsOk) matched++; else failed++;
    const interesting = samples.length < 10 && (k < 4 || c.channel === 'unicode-zoo' || c.channel === 'dev' && c.cols === 40);
    if (interesting) {
      samples.push({
        channel: c.channel, scrollLine: c.scrollLine, rows: c.rows, cols: c.cols,
        textSha256: sha256Hex(r.text), metricsSha256: sha256Hex(JSON.stringify(r.metrics)),
        matched: textOk && metricsOk, clippedRows: r.metrics.clippedRows, maxRowCells: r.metrics.maxRowCells,
        counts: r.metrics.counts,
        previewLines: r.text.split('\n').slice(0, 3),
      });
    }
  }
  return { cases: expected.cases.length, matched, failed, allMatched: failed === 0, elapsedMs: round3(nowMs() - t0), samples };
}

async function main() {
  if (!runtimeInfo().gcExposed) throw new Error('run_host.mjs must be launched with --expose-gc (Node: node --expose-gc, Bun: bun --expose-gc)');
  if (hostKind !== 'baseline' && hostKind !== 'optimized') throw new Error(`bad --host ${hostKind}`);
  const manifest = JSON.parse(fs.readFileSync(path.join(corpusDir, 'manifest.json'), 'utf8'));
  const expected = JSON.parse(fs.readFileSync(expectedPath, 'utf8'));
  fs.mkdirSync(path.dirname(outPath), { recursive: true });
  fs.mkdirSync(workRoot, { recursive: true });

  // Re-verify corpus digest against the manifest in every measured process.
  let corpusRaw = fs.readFileSync(path.join(corpusDir, 'messages.jsonl'));
  const corpusSha = createHash('sha256').update(corpusRaw).digest('hex');
  if (corpusSha !== manifest.sha256['messages.jsonl']) throw new Error('corpus sha256 does not match manifest');

  const startMem = measureMemory(true);
  const createT0 = nowMs();
  let host;
  const dataDir = path.join(workRoot, 'data');
  if (hostKind === 'baseline') host = await createBaseline({ corpusDir });
  else host = await createOptimized({ corpusDir, dataDir });
  const createMs = nowMs() - createT0;
  const afterCreateMem = measureMemory(true);

  // ---- ingest with checkpoints 100/500/1000/2000/5000/final ----
  const totalExpected = manifest.messages;
  const checkpoints = [];
  const checkpointSet = new Set(CHECKPOINTS);
  const ingestT0 = nowMs();
  let pos = 0;
  let count = 0;
  while (pos < corpusRaw.length) {
    const nl = corpusRaw.indexOf(0x0a, pos);
    if (nl === -1) break;
    if (nl > pos) {
      const msg = JSON.parse(corpusRaw.toString('utf8', pos, nl));
      await host.appendMessage(msg);
      count++;
      if (checkpointSet.has(count) || count === totalExpected) {
        const elapsed = nowMs() - ingestT0;
        const mem = measureMemory(true);
        checkpoints.push({
          messages: count,
          pctOfCorpus: round3((count / totalExpected) * 100),
          elapsedMs: round3(elapsed),
          final: count === totalExpected,
          memory: mem,
          deltaFromStart: delta(mem, startMem),
          deltaFromCreate: delta(mem, afterCreateMem),
        });
      }
    }
    pos = nl + 1;
  }
  const ingestMs = nowMs() - ingestT0;
  const finalT0 = nowMs();
  const fin = host.finalize();
  const finalizeMs = nowMs() - finalT0;
  // Release the harness's corpus buffer before the final memory sample.
  corpusRaw = null;
  const finalMem = measureMemory(true);

  const channels = fin.perChannel.map((c) => ({ id: c.id, messages: c.messages, rows: c.rows }));
  const statsAfterLoad = host.getStats();

  // ---- cold-open / reload child process (steady-state memory + expected-case check) ----
  const coldOpen = runColdOpen(corpusDir);

  // ---- correctness against reference digests ----
  const correctness = checkExpected(host, expected);
  const statsAfterCorrectness = host.getStats();

  // ---- scroll latency benchmark ----
  const scroll = await scrollBench(host, channels, null);
  const statsAfterScroll = host.getStats();

  // ---- channel switch benchmark ----
  const switches = await switchBench(host, channels);
  const statsAfterSwitches = host.getStats();

  // ---- negative + corruption controls ----
  const controls = await runControls({
    variant: hostKind, corpusDir, dataDir: hostKind === 'optimized' ? dataDir : null,
    workRoot: path.join(workRoot, 'controls'), channelInfo: channels, mainHost: host,
  });
  const statsFinal = host.getStats();
  host.close();

  const cacheSnapshots = {};
  if (hostKind === 'optimized') {
    cacheSnapshots.afterCorrectness = statsAfterCorrectness.caches;
    cacheSnapshots.afterScroll = statsAfterScroll.caches;
    cacheSnapshots.afterSwitches = statsAfterSwitches.caches;
    cacheSnapshots.afterControls = statsFinal.caches;
  }

  const result = {
    schema: 'ozma-discord-channel-bench/raw/1',
    runtime: runtimeInfo(),
    requestedRuntime: iface,
    host: hostKind,
    corpus: {
      path: corpusDir,
      messages: manifest.messages,
      messagesBytes: manifest.messagesBytes,
      sha256: corpusSha,
      manifestSeed: manifest.seed,
      channelCount: channels.length,
      channelBytes: Object.fromEntries(manifest.channels.map((c) => [c.id, c.bytes])),
      channelShas: Object.fromEntries(manifest.channels.map((c) => [c.id, c.sha256])),
    },
    finalize: fin,
    memory: {
      start: startMem,
      afterCreate: afterCreateMem,
      checkpoints,
      final: finalMem,
      deltas: {
        afterCreateFromStart: delta(afterCreateMem, startMem),
        finalFromStart: delta(finalMem, startMem),
        finalFromCreate: delta(finalMem, afterCreateMem),
      },
    },
    timing: {
      createMs: round3(createMs),
      ingestMs: round3(ingestMs),
      finalizeMs: round3(finalizeMs),
      appendMeanMs: round3(ingestMs / Math.max(1, fin.totalMessages)),
      totalLoadMs: round3(createMs + ingestMs + finalizeMs),
      checkpointElapsedMs: checkpoints.map((c) => ({ messages: c.messages, elapsedMs: c.elapsedMs })),
    },
    correctness,
    scrollBench: scroll,
    channelSwitches: switches,
    caches: hostKind === 'optimized' ? {
      caps: statsAfterLoad.cacheCaps,
      snapshots: cacheSnapshots,
      peaks: statsFinal.cachePeaks,
      budgetInvariantViolations: Object.values(statsFinal.caches).reduce((a, c) => a + c.budgetViolations, 0),
      final: statsFinal.caches,
    } : null,
    stats: {
      afterLoad: statsAfterLoad,
      afterCorrectness: statsAfterCorrectness,
      afterScroll: statsAfterScroll,
      afterSwitches: statsAfterSwitches,
      final: statsFinal,
    },
    coldOpen,
    controls,
  };
  fs.writeFileSync(outPath, JSON.stringify(result, null, 2) + '\n');
  const opt = result.caches ? `rowsEvict=${statsFinal.caches.rows.evictions} msgEvict=${statsFinal.caches.messages.evictions}` : `rowsRetained=${statsAfterLoad.retained.renderedRows}`;
  process.stdout.write(`${result.runtime.runtime}/${hostKind}: finalPss=${finalMem.pssMiB}MiB deltaFromCreate=${result.memory.deltas.finalFromCreate.pssMiB}MiB ingest=${result.timing.ingestMs}ms finalize=${result.timing.finalizeMs}ms scrollP50=${scroll.summary.p50Ms}ms correctness=${correctness.matched}/${correctness.cases} controls=${controls.pass} ${opt}\n`);
}

main().catch((err) => { console.error(err && err.stack ? err.stack : err); process.exit(1); });
