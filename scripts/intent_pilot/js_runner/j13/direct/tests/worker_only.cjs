'use strict';

// Regression probe: only the worker loads the addon (main does not dlopen it),
// creates a live external reply, and exits without an explicit release. The
// addon must stay mapped and finalize safely without a crash.

const path = require('path');
const { Worker, isMainThread, parentPort } = require('worker_threads');
const { writeJsonIfRequested } = require('./common.cjs');

function stockJoinReply(turn, lines) {
  const parts = new Array(lines);
  for (let j = 0; j < lines; j += 1) {
    parts[j] = `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  return `\`\`\`ts\n${parts.join('')}\`\`\`\nENDREPLY${String(turn).padStart(4, '0')}`;
}

if (!isMainThread) {
  const addon = require(path.resolve(__dirname, '..', 'direct.node'));
  const value = addon.reply(314, 100);
  if (value !== stockJoinReply(314, 100)) throw new Error('worker-only reply mismatch');
  parentPort.postMessage({ type: 'done', length: value.length, stats: JSON.parse(addon.stats()) });
  // Intentionally leave value live at worker exit.
} else {
  const results = {
    suite: 'worker_only',
    ok: false,
    addon_loaded_before_worker: Object.keys(require.cache).some((key) => key.endsWith('direct.node')),
    worker_exit_code: null,
    worker_stats: null,
    error: null,
  };
  const worker = new Worker(__filename);
  worker.once('message', (message) => {
    if (message && message.type === 'done') results.worker_stats = message.stats;
  });
  worker.once('error', (error) => {
    results.error = {
      name: error.name,
      message: String(error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
    };
  });
  worker.once('exit', (code) => {
    results.worker_exit_code = code;
    results.ok =
      code === 0 &&
      results.error === null &&
      results.addon_loaded_before_worker === false &&
      results.worker_stats &&
      results.worker_stats.live_bytes > 0 &&
      results.worker_stats.live_strings === 1;
    if (results.ok) {
      process.stdout.write(`worker_only ok: exit ${code}, addon only in worker\n`);
    } else {
      process.stderr.write('worker_only FAILED\n');
    }
    writeJsonIfRequested(process.argv, results);
    process.exitCode = results.ok ? 0 : 1;
  });
}
