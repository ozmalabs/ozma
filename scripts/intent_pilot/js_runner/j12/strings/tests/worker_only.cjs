'use strict';

// Regression probe: only the worker loads the native addon (the main isolate
// does not dlopen it), creates a live external string, and exits without
// closing its handle.  The addon must stay mapped and clean up without a crash.

const fs = require('fs');
const path = require('path');
const { Worker, isMainThread, parentPort, workerData } = require('worker_threads');
const { makePrivateDir, writeBacking, writeJsonIfRequested } = require('./common.cjs');

if (!isMainThread) {
  const addon = require(path.resolve(__dirname, '..', 'strings.node'));
  const handle = addon.open(workerData.filePath);
  const content = addon.external(handle, 0, 4096);
  if (content.length !== 4096 || content.charCodeAt(100) !== workerData.expected) {
    throw new Error('worker-only content mismatch');
  }
  parentPort.postMessage({ type: 'done', stats: JSON.parse(addon.stats(handle)) });
  // Intentionally leave handle open and content reachable at worker exit.
} else {
  const results = {
    suite: 'worker_only',
    ok: false,
    addon_loaded_before_worker: Object.keys(require.cache).some((key) => key.endsWith('strings.node')),
    worker_exit_code: null,
    worker_stats: null,
    error: null,
  };
  const dir = makePrivateDir();
  try {
    const units = new Array(8192);
    for (let i = 0; i < units.length; i += 1) units[i] = 0x4e00 + (i % 200);
    const filePath = path.join(dir, 'worker-only.bin');
    writeBacking(filePath, units, 0o400);
    const worker = new Worker(__filename, { workerData: { filePath, expected: units[100] } });
    worker.once('message', (message) => {
      if (message && message.type === 'done') results.worker_stats = message.stats;
    });
    worker.once('error', (error) => {
      results.error = { name: error.name, message: String(error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>') };
    });
    worker.once('exit', (code) => {
      results.worker_exit_code = code;
      results.ok = code === 0 && results.error === null && results.addon_loaded_before_worker === false;
      if (!results.ok) process.stderr.write('worker_only FAILED\n');
      else process.stdout.write(`worker_only ok: exit ${code}, addon only in worker\n`);
      try {
        fs.rmSync(dir, { recursive: true, force: true });
      } catch (_) {
        // Best-effort cleanup.
      }
      writeJsonIfRequested(process.argv, results);
      process.exitCode = results.ok ? 0 : 1;
    });
  } catch (error) {
    results.error = { name: error.name, message: String(error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>') };
    try {
      fs.rmSync(dir, { recursive: true, force: true });
    } catch (_) {
      // Best-effort cleanup.
    }
    writeJsonIfRequested(process.argv, results);
    process.exitCode = 1;
  }
}
