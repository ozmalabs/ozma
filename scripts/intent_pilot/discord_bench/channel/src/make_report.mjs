#!/usr/bin/env node
// Aggregates raw per-process results + parity into results/report.json, evaluates the explicit
// memory budget and records the selection. Usage: node src/make_report.mjs
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, '..');
const resultsDir = path.join(ROOT, 'results');
const rawDir = path.join(resultsDir, 'raw');

const KEYS = ['node-baseline', 'node-optimized', 'bun-baseline', 'bun-optimized'];
const raw = {};
for (const k of KEYS) raw[k] = JSON.parse(fs.readFileSync(path.join(rawDir, `${k}.json`), 'utf8'));
const parity = JSON.parse(fs.readFileSync(path.join(resultsDir, 'parity.json'), 'utf8'));
const manifest = JSON.parse(fs.readFileSync(path.join(ROOT, 'src', 'corpus', 'corpus', 'manifest.json'), 'utf8'));
const expected = JSON.parse(fs.readFileSync(path.join(resultsDir, 'expected.json'), 'utf8'));

function r3(n) { return Math.round(n * 1000) / 1000; }
function get(r, pathStr) {
  return pathStr.split('.').reduce((o, k) => (o == null ? undefined : o[k]), r);
}

function variantSummary(k) {
  const r = raw[k];
  const mem = r.memory;
  const cp = {};
  for (const c of mem.checkpoints) cp[c.final ? 'finalCheckpoint' : String(c.messages)] = {
    messages: c.messages, elapsedMs: c.elapsedMs,
    pssMiB: c.memory.pssMiB, rssMiB: c.memory.rssMiB, heapUsedMiB: c.memory.heapUsedMiB,
    deltaFromCreatePssMiB: c.deltaFromCreate.pssMiB,
  };
  const out = {
    runtime: r.runtime.runtime,
    runtimeVersion: r.runtime.runtime === 'bun' ? `bun ${r.runtime.bunVersion} (node compat ${r.runtime.nodeCompatVersion})` : `node ${r.runtime.nodeCompatVersion}`,
    host: r.host,
    memory: {
      start: { pssMiB: mem.start.pssMiB, rssMiB: mem.start.rssMiB, heapUsedMiB: mem.start.heapUsedMiB },
      afterCreate: { pssMiB: mem.afterCreate.pssMiB, rssMiB: mem.afterCreate.rssMiB, heapUsedMiB: mem.afterCreate.heapUsedMiB },
      checkpoints: cp,
      final: { pssMiB: mem.final.pssMiB, rssMiB: mem.final.rssMiB, heapUsedMiB: mem.final.heapUsedMiB, heapTotalMiB: r3(mem.final.heapTotalBytes / 1048576) },
      deltas: mem.deltas,
    },
    timing: {
      createMs: r.timing.createMs, ingestMs: r.timing.ingestMs, finalizeMs: r.timing.finalizeMs,
      appendMeanMs: r.timing.appendMeanMs, totalLoadMs: r.timing.totalLoadMs,
      coldOpenMs: r.coldOpen.error ? null : r.coldOpen.timing.openMs,
      firstSwitchMs: r.coldOpen.error ? null : r.coldOpen.timing.firstSwitchMs,
      firstViewportMs: r.coldOpen.error ? null : r.coldOpen.timing.firstViewportMs,
    },
    correctness: {
      expectedCases: r.correctness.cases, matched: r.correctness.matched, failed: r.correctness.failed,
      allMatched: r.correctness.allMatched,
      coldOpenMatched: r.coldOpen.expectedMatched, coldOpenMismatched: r.coldOpen.expectedMismatched,
    },
    scroll: { ...r.scrollBench.summary, digestOfViewportDigests: r.scrollBench.digestOfViewportDigests, byPhase: Object.fromEntries(Object.entries(r.scrollBench.byPhase).map(([name, v]) => [name, v.summary])) },
    channelSwitches: { ...r.channelSwitches.summary, coldSwitches: r.channelSwitches.coldSwitches, warmSwitches: r.channelSwitches.warmSwitches, allRowsMatch: r.channelSwitches.allRowsMatch },
    coldOpen: r.coldOpen.error ? { error: r.coldOpen } : {
      mode: r.coldOpen.mode,
      expectedMatched: r.coldOpen.expectedMatched, expectedCases: r.coldOpen.expectedCases,
      memory: {
        startPssMiB: r.coldOpen.memory.start.pssMiB,
        afterOpenPssMiB: r.coldOpen.memory.afterOpen.pssMiB,
        steadyStatePssMiB: r.coldOpen.memory.steadyState.pssMiB,
        deltaAfterOpenPssMiB: r.coldOpen.memory.deltaAfterOpenPssMiB,
        deltaSteadyPssMiB: r.coldOpen.memory.deltaSteadyPssMiB,
        deltaSteadyRssMiB: r.coldOpen.memory.deltaSteadyRssMiB,
        deltaSteadyHeapUsedMiB: r.coldOpen.memory.deltaSteadyHeapUsedMiB,
      },
      timing: r.coldOpen.timing,
      counters: r.coldOpen.stats.counters,
      caches: r.coldOpen.stats.caches || null,
    },
    coldOpenDeltaSteadyPssMiB: r.coldOpen.memory.deltaSteadyPssMiB,
    coldOpenDeltaAfterOpenPssMiB: r.coldOpen.memory.deltaAfterOpenPssMiB,
    coldOpenSteadyPssMiB: r.coldOpen.memory.steadyState.pssMiB,
    coldOpenParsedMessages: r.coldOpen.stats.counters.parsedMessages,
    controlsPass: r.controls.pass,
  };
  if (r.host === 'optimized') {
    out.caches = {
      caps: r.caches.caps,
      final: r.caches.final,
      peaks: r.caches.peaks,
      budgetInvariantViolations: r.caches.budgetInvariantViolations,
      snapshots: r.caches.snapshots,
    };
    out.counters = r.stats.final.counters;
    out.disk = r.stats.final.disk;
  } else {
    out.retained = r.stats.afterLoad.retained;
    out.counters = r.stats.final.counters;
  }
  return out;
}

const summaries = {};
for (const k of KEYS) summaries[k] = variantSummary(k);

function check(name, requirement, appliesTo, actualByVariant, passByVariant) {
  return { name, requirement, appliesTo, variants: Object.fromEntries(KEYS.map((k) => [k, { actual: actualByVariant[k], pass: passByVariant[k] }])) };
}

const crit = [];
// C1 parity + correctness
crit.push(check('viewport_parity',
  'Host viewport text and metrics match the independent reference for every expected case; oracle parity report allEqual',
  'all',
  Object.fromEntries(KEYS.map((k) => [k, `${summaries[k].correctness.matched}/${summaries[k].correctness.expectedCases} expected cases, cold-open ${summaries[k].correctness.coldOpenMatched}/${summaries[k].correctness.expectedCases}; oracle cases=${parity.cases} allEqual=${parity.allEqual}`])),
  Object.fromEntries(KEYS.map((k) => [k, summaries[k].correctness.allMatched && parity.allEqual && summaries[k].correctness.coldOpenMismatched === 0]))));
// C2 controls
crit.push(check('negative_and_corruption_controls', 'All argument, atomic-ingest, channel-switch and corruption controls pass (optimized detects tampered transcript/index/manifest with typed codes)',
  'all',
  Object.fromEntries(KEYS.map((k) => [k, summaries[k].controlsPass])),
  Object.fromEntries(KEYS.map((k) => [k, summaries[k].controlsPass === true]))));
// C3 final PSS absolute
crit.push(check('final_pss_le_70MiB', 'Final PSS after ingest/finalize <= 70 MiB',
  'all',
  Object.fromEntries(KEYS.map((k) => [k, `${raw[k].memory.final.pssMiB} MiB`])),
  Object.fromEntries(KEYS.map((k) => [k, raw[k].memory.final.pssMiB <= 70]))));
// C4 incremental load-phase PSS
crit.push(check('load_phase_incremental_pss_le_32MiB', 'Final PSS minus PSS right after host creation <= 32 MiB (harness+corpus read overhead excluded)',
  'all',
  Object.fromEntries(KEYS.map((k) => [k, `${raw[k].memory.deltas.finalFromCreate.pssMiB} MiB`])),
  Object.fromEntries(KEYS.map((k) => [k, raw[k].memory.deltas.finalFromCreate.pssMiB <= 32]))));
// C5 savings vs baseline per runtime
for (const rt of ['node', 'bun']) {
  const b = raw[`${rt}-baseline`].memory.final.pssMiB;
  const o = raw[`${rt}-optimized`].memory.final.pssMiB;
  const pct = r3(((b - o) / b) * 100);
  summaries[`${rt}-baseline`].comparison = summaries[`${rt}-baseline`].comparison || {};
  summaries[`${rt}-optimized`].comparison = { baselineFinalPssMiB: b, optimizedFinalPssMiB: o, finalPssReductionPct: pct };
  crit.push(check(`final_pss_reduction_vs_baseline_${rt}`,
    'Optimized final PSS is at least 35% lower than baseline final PSS on the same runtime',
    'optimized',
    { [`${rt}-baseline`]: `${b} MiB (baseline reference)`, [`${rt}-optimized`]: `${o} MiB (${pct}% lower)` },
    { [`${rt}-baseline`]: true, [`${rt}-optimized`]: pct >= 35 }));
  const bd = raw[`${rt}-baseline`].memory.deltas.finalFromCreate.pssMiB;
  const od = raw[`${rt}-optimized`].memory.deltas.finalFromCreate.pssMiB;
  const factor = r3(bd / od);
  summaries[`${rt}-optimized`].comparison.loadIncrementalFactor = factor;
  crit.push(check(`load_incremental_pss_factor_${rt}`,
    'Baseline load-phase incremental PSS is at least 2.0x optimized load-phase incremental PSS on the same runtime',
    'optimized',
    { [`${rt}-baseline`]: `${bd} MiB`, [`${rt}-optimized`]: `${od} MiB (${factor}x lower)` },
    { [`${rt}-baseline`]: true, [`${rt}-optimized`]: factor >= 2.0 }));
  crit.push(check(`cold_open_steady_pss_le_40MiB_${rt}`,
    'Optimized cold-open steady-state PSS (after rendering all expected cases) <= 40 MiB absolute',
    'optimized',
    { [`${rt}-baseline`]: `${raw[`${rt}-baseline`].coldOpen.memory.steadyState.pssMiB} MiB (re-ingest)`, [`${rt}-optimized`]: `${raw[`${rt}-optimized`].coldOpen.memory.steadyState.pssMiB} MiB (open)` },
    { [`${rt}-baseline`]: true, [`${rt}-optimized`]: raw[`${rt}-optimized`].coldOpen.memory.steadyState.pssMiB <= 40 }));
}

// C6 cold-open bounded parse
crit.push(check('cold_open_parsed_messages_le_250', 'Cold-open optimized host parses <= 250 of 6000 messages to render all expected cases (lazy + read-ahead bounded)',
  'optimized',
  Object.fromEntries(KEYS.map((k) => [k, raw[k].host === 'optimized' ? `${summaries[k].coldOpenParsedMessages} messages parsed` : 'n/a (baseline parses all at ingest)'])),
  Object.fromEntries(KEYS.map((k) => [k, raw[k].host === 'baseline' ? true : summaries[k].coldOpenParsedMessages <= 250]))));
// C7 cache caps invariant + evictions
const capViolations = {};
const capPeaksOk = {};
const evictionsOk = {};
for (const k of KEYS) {
  if (raw[k].host !== 'optimized') { capViolations[k] = true; capPeaksOk[k] = true; evictionsOk[k] = true; continue; }
  const c = raw[k].caches.final;
  capViolations[k] = raw[k].caches.budgetInvariantViolations === 0;
  capPeaksOk[k] = Object.values(c).every((s) => s.bytes <= s.maxBytes && s.entries <= s.maxEntries && s.peakBytes <= s.maxBytes && s.peakEntries <= s.maxEntries);
  evictionsOk[k] = Object.entries(c).every(([name, s]) => name === 'replies' || name === 'embeds' || name === 'tokens' || name === 'messages' || name === 'rows' ? s.evictions > 0 : true);
}
crit.push(check('cache_byte_cap_invariant', 'All 5 byte-capped LRU caches stay within maxBytes/maxEntries at every point; zero budgetViolations',
  'optimized',
  Object.fromEntries(KEYS.map((k) => [k, raw[k].host === 'optimized' ? `violations=${raw[k].caches.budgetInvariantViolations}, peaksOk=${capPeaksOk[k]}` : 'n/a'])),
  Object.fromEntries(KEYS.map((k) => [k, capViolations[k] && capPeaksOk[k]]))));
crit.push(check('cache_evictions_exercised', 'Every one of the 5 LRU caches (messages/tokens/rows/embeds/replies) records evictions > 0 during the scroll/switch workload',
  'optimized',
  Object.fromEntries(KEYS.map((k) => [k, raw[k].host === 'optimized' ? Object.entries(raw[k].caches.final).map(([n, s]) => `${n}:${s.evictions}`).join(' ') : 'n/a'])),
  Object.fromEntries(KEYS.map((k) => [k, evictionsOk[k]]))));
// C8 bounded per-viewport parse
crit.push(check('max_messages_parsed_per_viewport_le_40', 'At most 40 messages parsed for any single viewport (visible + READ_AHEAD=4)',
  'optimized',
  Object.fromEntries(KEYS.map((k) => [k, raw[k].host === 'optimized' ? `${raw[k].stats.final.counters.maxMessagesParsedPerViewport} (cold-open max ${raw[k].coldOpen.stats.counters.maxMessagesParsedPerViewport})` : 'n/a'])),
  Object.fromEntries(KEYS.map((k) => [k, raw[k].host === 'baseline' ? true : raw[k].stats.final.counters.maxMessagesParsedPerViewport <= 40]))));
// C9 scroll latency
crit.push(check('scroll_median_le_2ms', 'Overall scroll render median (p50) <= 2.0 ms',
  'all',
  Object.fromEntries(KEYS.map((k) => [k, `${raw[k].scrollBench.summary.p50Ms} ms`])),
  Object.fromEntries(KEYS.map((k) => [k, raw[k].scrollBench.summary.p50Ms <= 2.0]))));
// C10 switch latency
crit.push(check('channel_switch_p50_le_2ms', 'Channel switch median (p50) <= 2.0 ms',
  'all',
  Object.fromEntries(KEYS.map((k) => [k, `${raw[k].channelSwitches.summary.p50Ms} ms`])),
  Object.fromEntries(KEYS.map((k) => [k, raw[k].channelSwitches.summary.p50Ms <= 2.0]))));

// Fill per-runtime criteria for non-applicable variants so every variant has an entry.
for (const c of crit) {
  for (const k of KEYS) {
    if (!c.variants[k] || c.variants[k].actual === undefined) c.variants[k] = { actual: 'n/a (not applicable to this variant)', pass: true };
  }
}

const variantCriteria = {};
for (const k of KEYS) {
  const host = raw[k].host;
  const rows = [];
  for (const c of crit) {
    if (c.appliesTo === 'all' || c.appliesTo === host) {
      rows.push({ name: c.name, requirement: c.requirement, actual: c.variants[k].actual, pass: c.variants[k].pass });
    }
  }
  variantCriteria[k] = { passed: rows.every((r) => r.pass), failed: rows.filter((r) => !r.pass).map((r) => r.name), criteria: rows };
}

const eligible = KEYS.filter((k) => variantCriteria[k].passed);
const ranking = eligible.map((k) => ({
  variant: k,
  loadPhaseDeltaPssMiB: raw[k].memory.deltas.finalFromCreate.pssMiB,
  coldOpenDeltaAfterOpenPssMiB: raw[k].coldOpen.memory.deltaAfterOpenPssMiB,
  coldOpenDeltaSteadyPssMiB: raw[k].coldOpen.memory.deltaSteadyPssMiB,
  coldOpenSteadyPssMiB: raw[k].coldOpen.memory.steadyState.pssMiB,
  scrollP50Ms: raw[k].scrollBench.summary.p50Ms,
  switchP50Ms: raw[k].channelSwitches.summary.p50Ms,
  ingestMs: raw[k].timing.ingestMs,
})).sort((a, b) => (
  a.loadPhaseDeltaPssMiB - b.loadPhaseDeltaPssMiB
  || a.coldOpenDeltaSteadyPssMiB - b.coldOpenDeltaSteadyPssMiB
  || a.scrollP50Ms - b.scrollP50Ms
  || a.ingestMs - b.ingestMs
));

const rejected = KEYS.filter((k) => !eligible.includes(k)).map((k) => ({ variant: k, failedCriteria: variantCriteria[k].failed }));
const selection = eligible.length === 0 ? { selectedVariant: null, selectedHost: null, selectedRuntime: null, eligible, ranking, reason: 'no variant passed the memory budget', alternate: null, rejected } : {
  selectedVariant: ranking[0].variant,
  selectedHost: raw[ranking[0].variant].host,
  selectedRuntime: raw[ranking[0].variant].runtime.runtime,
  eligible,
  ranking,
  rankingRule: 'Among budget-passing variants: lowest load-phase incremental PSS (final - afterCreate), then lowest cold-open steady-state PSS delta, then lowest scroll median, then lowest ingest time.',
  reason: `${ranking[0].variant} passes all budget criteria and ranks first: load-phase incremental PSS ${ranking[0].loadPhaseDeltaPssMiB} MiB, cold-open PSS delta ${ranking[0].coldOpenDeltaSteadyPssMiB} MiB (steady ${ranking[0].coldOpenSteadyPssMiB} MiB), scroll p50 ${ranking[0].scrollP50Ms} ms.`,
  alternate: ranking.length > 1 ? { variant: ranking[1].variant, note: `Runner-up: scroll p50 ${ranking[1].scrollP50Ms} ms and ingest ${ranking[1].ingestMs} ms, but load-phase incremental PSS ${ranking[1].loadPhaseDeltaPssMiB} MiB and cold-open delta ${ranking[1].coldOpenDeltaSteadyPssMiB} MiB.` } : null,
  rejected,
};

const report = {
  schema: 'ozma-discord-channel-bench/report/1',
  corpus: {
    messages: manifest.messages,
    messagesBytes: manifest.messagesBytes,
    sha256: manifest.sha256['messages.jsonl'],
    channelsSha256: Object.fromEntries(manifest.channels.map((c) => [c.id, c.sha256])),
    channels: manifest.channels.map((c) => ({ id: c.id, messages: c.messages, bytes: c.bytes })),
    seed: manifest.seed,
    kinds: manifest.kinds,
    features: manifest.features,
    totalRows: parity.corpus.totalRows,
  },
  parity: {
    cases: parity.cases, textMatched: parity.textMatched, metricsMatched: parity.metricsMatched,
    allEqual: parity.allEqual, mismatches: parity.mismatches,
    exhaustiveUnicodeSweep: parity.exhaustiveUnicodeSweep,
    tags: parity.tags, byChannel: parity.byChannel, shapes: parity.shapes,
    rowHeightHelperMismatches: parity.rowHeightHelperMismatches,
    verifyMs: parity.verifyMs,
    independentReference: parity.independentReference,
    hostsLoad: parity.hosts,
    sampleCases: parity.sampleCases,
    expectedCases: expected.cases.length,
  },
  variants: summaries,
  memoryBudget: {
    rules: [
      'final PSS after ingest <= 70 MiB (all hosts)',
      'load-phase incremental PSS (final PSS - PSS after host creation) <= 32 MiB (all hosts)',
      'optimized final PSS >= 35% lower than baseline final PSS per runtime',
      'baseline load-phase incremental PSS >= 2.0x optimized load-phase incremental PSS per runtime',
      'optimized cold-open steady-state PSS (after all expected cases rendered) <= 40 MiB absolute',
      'optimized cold-open parses <= 250 of 6000 messages',
      'all 5 caches stay within byte/entry caps with zero budget violations and each records evictions > 0',
      'max messages parsed per viewport <= 40',
      'scroll median <= 2.0 ms; channel switch median <= 2.0 ms',
      'viewport parity & correctness 100%; all negative/corruption controls pass',
    ],
    criteria: crit,
    variants: variantCriteria,
    passed: eligible,
    anyPassed: eligible.length > 0,
  },
  selection,
  samples: {
    memoryCheckpoints: Object.fromEntries(KEYS.map((k) => [k, summaries[k].memory.checkpoints])),
    scroll: Object.fromEntries(KEYS.map((k) => [k, { summary: raw[k].scrollBench.summary, byPhase: Object.fromEntries(Object.entries(raw[k].scrollBench.byPhase).map(([n, v]) => [n, { summary: v.summary, samples: v.samples }])) }])),
    channelSwitches: Object.fromEntries(KEYS.map((k) => [k, { summary: raw[k].channelSwitches.summary, samples: raw[k].channelSwitches.samples }])),
    correctness: Object.fromEntries(KEYS.map((k) => [k, { matched: raw[k].correctness.matched, cases: raw[k].correctness.cases, samples: raw[k].correctness.samples }])),
    cachePeaks: Object.fromEntries(KEYS.filter((k) => raw[k].host === 'optimized').map((k) => [k, raw[k].caches.peaks])),
    coldOpen: Object.fromEntries(KEYS.map((k) => [k, { timing: raw[k].coldOpen.timing, memory: raw[k].coldOpen.error ? null : raw[k].coldOpen.memory, counters: raw[k].coldOpen.error ? null : raw[k].coldOpen.stats.counters, caches: raw[k].coldOpen.error ? null : raw[k].coldOpen.stats.caches }])),
    controls: Object.fromEntries(KEYS.map((k) => [k, raw[k].controls])),
  },
  raw: raw,
  rawFiles: KEYS.map((k) => `results/raw/${k}.json`),
};

fs.writeFileSync(path.join(resultsDir, 'report.json'), JSON.stringify(report, null, 2) + '\n');
process.stdout.write(`report: budgetPassed=${eligible.join(',')} selected=${selection.selectedVariant} rejected=${selection.rejected.map((r) => `${r.variant}[${r.failedCriteria.join('+')}]`).join(',')}\n`);
