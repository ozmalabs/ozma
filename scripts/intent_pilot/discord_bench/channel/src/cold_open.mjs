#!/usr/bin/env node
// Separate --expose-gc child process: measures cold open / reload behaviour and steady-state
// memory after rendering the reference expected cases. Parent: run_host.mjs.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createHost as createBaseline } from './host_baseline.mjs';
import { createHost as createOptimized } from './host_optimized.mjs';
import { sha256Hex } from './shared/metrics.mjs';
import { measureMemory, runtimeInfo, nowMs, round3 } from './shared/measure.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));

function arg(name, fallback) {
  const i = process.argv.indexOf(name);
  return i !== -1 && i + 1 < process.argv.length ? process.argv[i + 1] : fallback;
}

async function main() {
  const hostKind = arg('--host');
  const corpusDir = path.resolve(arg('--corpus', path.join(HERE, 'corpus', 'corpus')));
  const dataDir = arg('--data-dir', '');
  const expectedPath = arg('--expected', '');
  const expected = expectedPath && fs.existsSync(expectedPath) ? JSON.parse(fs.readFileSync(expectedPath, 'utf8')) : { cases: [] };
  const start = measureMemory(true);
  let host;
  let afterOpen;
  let openMs = 0;
  let switchMs = null;
  let firstViewportMs = null;
  let mode;
  if (hostKind === 'baseline') {
    mode = 'reingest';
    const raw = fs.readFileSync(path.join(corpusDir, 'messages.jsonl'));
    const t0 = nowMs();
    host = await createBaseline({ corpusDir });
    let pos = 0;
    while (pos < raw.length) {
      const nl = raw.indexOf(0x0a, pos);
      if (nl === -1) break;
      if (nl > pos) await host.appendMessage(JSON.parse(raw.toString('utf8', pos, nl)));
      pos = nl + 1;
    }
    host.finalize();
    openMs = nowMs() - t0;
    afterOpen = measureMemory(true);
  } else {
    mode = 'open';
    const t0 = nowMs();
    host = await createOptimized({ corpusDir, dataDir, mode: 'open' });
    openMs = nowMs() - t0;
    const t1 = nowMs();
    await host.switchChannel('general');
    switchMs = nowMs() - t1;
    const t2 = nowMs();
    host.renderViewport('general', 100, 36, 80);
    firstViewportMs = nowMs() - t2;
    afterOpen = measureMemory(true);
  }
  let matched = 0;
  let mismatched = 0;
  const renderTimes = [];
  for (const c of expected.cases) {
    const t = nowMs();
    const r = host.renderViewport(c.channel, c.scrollLine, c.rows, c.cols);
    renderTimes.push(nowMs() - t);
    const textOk = sha256Hex(r.text) === c.textSha256;
    const metricsOk = sha256Hex(JSON.stringify(r.metrics)) === c.metricsSha256;
    if (textOk && metricsOk) matched++;
    else mismatched++;
  }
  const steady = measureMemory(true);
  const stats = host.getStats();
  host.close();
  const renderSorted = renderTimes.slice().sort((a, b) => a - b);
  const out = {
    runtime: runtimeInfo(),
    host: hostKind,
    mode,
    expectedCases: expected.cases.length,
    expectedMatched: matched,
    expectedMismatched: mismatched,
    memory: {
      start,
      afterOpen,
      steadyState: steady,
      deltaAfterOpenPssMiB: round3(afterOpen.pssMiB - start.pssMiB),
      deltaAfterOpenRssMiB: round3(afterOpen.rssMiB - start.rssMiB),
      deltaSteadyPssMiB: round3(steady.pssMiB - start.pssMiB),
      deltaSteadyRssMiB: round3(steady.rssMiB - start.rssMiB),
      deltaSteadyHeapUsedMiB: round3((steady.heapUsedBytes - start.heapUsedBytes) / 1048576),
    },
    timing: {
      openMs: round3(openMs),
      firstSwitchMs: switchMs === null ? null : round3(switchMs),
      firstViewportMs: firstViewportMs === null ? null : round3(firstViewportMs),
      renderAllCasesMs: round3(renderTimes.reduce((a, b) => a + b, 0)),
      renderMedianMs: renderSorted.length ? round3(renderSorted[Math.floor(renderSorted.length / 2)]) : null,
    },
    stats,
  };
  process.stdout.write(JSON.stringify(out) + '\n');
}

main().catch((err) => { process.stderr.write(String(err && err.stack || err) + '\n'); process.exit(1); });
