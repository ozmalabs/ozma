#!/usr/bin/env node
// Oracle parity runner: compares baseline host, optimized host and the independent reference
// for byte-identical viewport text and metrics over a large deterministic case set.
// Usage: node src/verify.mjs [--corpus <dir>] [--out <resultsDir>] [--work <tmpDir>]
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createHash } from 'node:crypto';
import { createHost as createBaseline } from './host_baseline.mjs';
import { createHost as createOptimized } from './host_optimized.mjs';
import { createReference } from './reference.mjs';
import { loadMeta } from './shared/meta.mjs';
import { rowCountLean } from './shared/rowheight.mjs';
import { rowCountFor } from './shared/render.mjs';
import { Rng } from './shared/prng.mjs';
import { sha256Hex } from './shared/metrics.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, '..');

function arg(name, fallback) {
  const i = process.argv.indexOf(name);
  return i !== -1 && i + 1 < process.argv.length ? process.argv[i + 1] : fallback;
}

const corpusDir = path.resolve(arg('--corpus', path.join(HERE, 'corpus', 'corpus')));
const outDir = path.resolve(arg('--out', path.join(ROOT, 'results')));
const workDir = path.resolve(arg('--work', '/tmp/opencode/ozma-discord-bench/verify'));

async function main() {
  const manifest = JSON.parse(fs.readFileSync(path.join(corpusDir, 'manifest.json'), 'utf8'));
  const meta = loadMeta(corpusDir);
  const rawLines = fs.readFileSync(path.join(corpusDir, 'messages.jsonl'), 'utf8').trimEnd().split('\n');

  // Row-height helper parity (lean counter vs full renderer placeholder).
  let rowHeightMismatches = 0;
  for (const line of rawLines) {
    const m = JSON.parse(line);
    if (rowCountLean(m, meta) !== rowCountFor(m, meta)) rowHeightMismatches++;
  }

  const t0 = performance.now();
  const base = await createBaseline({ corpusDir });
  for (const line of rawLines) await base.appendMessage(JSON.parse(line));
  const baseFin = base.finalize();
  const baseMs = performance.now() - t0;

  const t1 = performance.now();
  const optDir = path.join(workDir, 'optimized');
  const opt = await createOptimized({ corpusDir, dataDir: optDir });
  for (const line of rawLines) await opt.appendMessage(JSON.parse(line));
  const optFin = opt.finalize();
  const optMs = performance.now() - t1;

  const t2 = performance.now();
  const ref = createReference(corpusDir);
  const refMs = performance.now() - t2;
  const infos = ref.channelInfo().map((c) => ({ id: c.id, messages: c.messages, rows: c.totalRows }));

  const caseSpecs = [];
  const rng = new Rng(0xca5e5eed);
  const addCase = (channel, scrollLine, rows, cols, tag) => {
    const ci = infos.find((c) => c.id === channel);
    if (scrollLine < 0 || scrollLine >= ci.rows) return;
    caseSpecs.push({ channel, scrollLine, rows, cols, tag });
  };

  // Sampled grid across all channels and viewport shapes (cols narrow..wide, rows 30/36/40).
  for (const ci of infos) {
    const rowsChoices = [30, 36, 40];
    const colChoices = [24, 40, 64, 72, 80, 120];
    for (const cols of colChoices) {
      const rows = rowsChoices[(cols + ci.id.length) % rowsChoices.length];
      const fixed = [0, 1, 7, 35, 36, rows - 1, Math.floor(ci.rows * 0.25), Math.floor(ci.rows * 0.5), Math.floor(ci.rows * 0.75), ci.rows - rows, ci.rows - 2, ci.rows - 1];
      for (const s of fixed) addCase(ci.id, s, rows, cols, 'grid-fixed');
      for (let k = 0; k < 4; k++) addCase(ci.id, rng.int(ci.rows), rows, cols, 'grid-random');
    }
    // Dense stride sweep with rotating shapes.
    const shapes = [[36, 40], [30, 64], [40, 120], [24, 32], [36, 80]];
    let shape = 0;
    for (let s = 0; s < ci.rows; s += 17) {
      const [rows, cols] = shapes[shape++ % shapes.length];
      addCase(ci.id, s, rows, cols, 'stride17');
    }
  }
  // Exhaustive: EVERY scrollLine in unicode-zoo (wide/combining/RTL/emoji/code/embed/reactions).
  const zoo = infos.find((c) => c.id === 'unicode-zoo');
  for (let s = 0; s < zoo.rows; s++) addCase('unicode-zoo', s, 24, 48, 'unicode-exhaustive');

  let checked = 0;
  let textMatched = 0;
  let metricsMatched = 0;
  const mismatches = [];
  const sampleCases = [];
  const byChannel = {};
  for (const id of meta.channelIds) byChannel[id] = { cases: 0, rows: infos.find((c) => c.id === id).rows, matched: 0 };
  const shapeCounts = new Map();
  const startedVerify = performance.now();
  for (let ci = 0; ci < caseSpecs.length; ci++) {
    const c = caseSpecs[ci];
    const r = ref.renderViewport(c.channel, c.scrollLine, c.rows, c.cols);
    const b = base.renderViewport(c.channel, c.scrollLine, c.rows, c.cols);
    const o = opt.renderViewport(c.channel, c.scrollLine, c.rows, c.cols);
    checked++;
    byChannel[c.channel].cases++;
    const shapeKey = `${c.rows}x${c.cols}`;
    shapeCounts.set(shapeKey, (shapeCounts.get(shapeKey) || 0) + 1);
    const rMetrics = JSON.stringify(r.metrics);
    const bMetrics = JSON.stringify(b.metrics);
    const oMetrics = JSON.stringify(o.metrics);
    const textOk = b.text === r.text && o.text === r.text;
    const metricsOk = bMetrics === rMetrics && oMetrics === rMetrics;
    if (textOk) textMatched++;
    if (metricsOk) metricsMatched++;
    if (textOk && metricsOk) {
      byChannel[c.channel].matched++;
    } else if (mismatches.length < 12) {
      let detail = null;
      if (!textOk) {
        const bl = b.text.split('\n');
        const rl = r.text.split('\n');
        for (let k = 0; k < Math.max(bl.length, rl.length); k++) {
          if (bl[k] !== rl[k]) { detail = { line: k, baseline: bl[k], reference: rl[k], optimized: o.text.split('\n')[k] }; break; }
        }
      }
      mismatches.push({ ...c, baselineTextEq: b.text === r.text, optimizedTextEq: o.text === r.text, baselineMetricsEq: bMetrics === rMetrics, optimizedMetricsEq: oMetrics === rMetrics, detail });
    }
    if (c.tag === 'grid-fixed' || c.tag === 'unicode-exhaustive') {
      if (sampleCases.length < 24 && (ci % 97 === 0 || c.scrollLine === 0 || c.scrollLine === infos.find((x) => x.id === c.channel).rows - 1)) {
        sampleCases.push({
          channel: c.channel, scrollLine: c.scrollLine, rows: c.rows, cols: c.cols, tag: c.tag,
          textSha256: sha256Hex(r.text), metricsSha256: sha256Hex(rMetrics),
          textBytes: Buffer.byteLength(r.text, 'utf8'), clippedRows: r.metrics.clippedRows, lastLine: r.metrics.lastLine,
          firstRow: r.text.split('\n')[0].slice(0, 100),
        });
      }
    }
  }
  const verifyMs = performance.now() - startedVerify;

  // Expected-case sample for in-process host checks during measured runs.
  const expected = [];
  const expectedIdx = new Set();
  for (let k = 0; k < caseSpecs.length && expected.length < 140; k++) {
    const c = caseSpecs[k];
    if (c.tag === 'grid-fixed' || (c.tag === 'unicode-exhaustive' && c.scrollLine % 211 === 0)) {
      if (expectedIdx.has(k)) continue;
      expectedIdx.add(k);
      const r = ref.renderViewport(c.channel, c.scrollLine, c.rows, c.cols);
      expected.push({
        channel: c.channel, scrollLine: c.scrollLine, rows: c.rows, cols: c.cols,
        textSha256: sha256Hex(r.text),
        metricsSha256: sha256Hex(JSON.stringify(r.metrics)),
        textBytes: r.metrics.textBytes, totalRows: r.metrics.totalRows,
      });
    }
  }

  const totalRows = infos.reduce((a, c) => a + c.rows, 0);
  const allEqual = checked === textMatched && checked === metricsMatched && mismatches.length === 0
    && rowHeightMismatches === 0 && baseFin.totalRows === totalRows && optFin.totalRows === totalRows
    && JSON.stringify(baseFin.perChannel) === JSON.stringify(infos.map((c) => ({ id: c.id, messages: c.messages, rows: c.rows })))
    && JSON.stringify(optFin.perChannel) === JSON.stringify(infos.map((c) => ({ id: c.id, messages: c.messages, rows: c.rows })));

  const parity = {
    generatedBy: 'src/verify.mjs',
    corpus: {
      messages: manifest.messages,
      messagesBytes: manifest.messagesBytes,
      sha256: manifest.sha256['messages.jsonl'],
      totalRows,
    },
    independentReference: {
      file: 'src/reference.mjs',
      note: 'Does not import shared/render.mjs, shared/metrics.mjs, or either host; loads full corpus and renders every row eagerly.',
      loadMs: Math.round(refMs * 1000) / 1000,
    },
    hosts: {
      baseline: { totalMessages: baseFin.totalMessages, totalRows: baseFin.totalRows, ingestMs: Math.round(baseMs * 1000) / 1000 },
      optimized: { totalMessages: optFin.totalMessages, totalRows: optFin.totalRows, ingestMs: Math.round(optMs * 1000) / 1000 },
    },
    cases: checked,
    textMatched,
    metricsMatched,
    mismatches,
    rowHeightHelperMismatches: rowHeightMismatches,
    allEqual,
    verifyMs: Math.round(verifyMs * 1000) / 1000,
    byChannel,
    shapes: Object.fromEntries([...shapeCounts.entries()].sort()),
    tags: (() => { const t = {}; for (const c of caseSpecs) t[c.tag] = (t[c.tag] || 0) + 1; return t; })(),
    exhaustiveUnicodeSweep: { channel: 'unicode-zoo', everyScrollLine: true, totalRows: zoo.rows, rows: 24, cols: 48, cases: zoo.rows },
    sampleCases,
    expectedCases: expected.length,
  };
  fs.mkdirSync(outDir, { recursive: true });
  fs.writeFileSync(path.join(outDir, 'parity.json'), JSON.stringify(parity, null, 2) + '\n');
  fs.writeFileSync(path.join(outDir, 'expected.json'), JSON.stringify({ generatedBy: 'src/verify.mjs', corpusSha256: manifest.sha256['messages.jsonl'], cases: expected }, null, 2) + '\n');
  process.stdout.write(`parity: cases=${checked} textMatched=${textMatched} metricsMatched=${metricsMatched} rowHeightMismatches=${rowHeightMismatches} allEqual=${allEqual} verifyMs=${parity.verifyMs}\n`);
  if (!allEqual) process.exitCode = 1;
}

main().catch((err) => { console.error(err); process.exit(1); });
