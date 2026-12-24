'use strict';

const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const { Worker, isMainThread, parentPort, workerData } = require('worker_threads');
const {
  loadAddon,
  makePrivateDir,
  writeBacking,
  parseStats,
  writeJsonIfRequested,
  forceGc,
} = require('./common.cjs');

if (!isMainThread) {
  const addon = loadAddon();
  const fileBuffer = fs.readFileSync(workerData.filePath);
  const totalUnits = fileBuffer.length / 2;
  const rangeUnits = workerData.rangeUnits;
  const workerId = workerData.workerId;
  let handle = addon.open(workerData.filePath);
  let strings = [];

  function makeRange(index) {
    const offset = (workerId * 137 + index * 211) % (totalUnits - rangeUnits);
    const value = addon.external(handle, offset, rangeUnits);
    const bytes = fileBuffer.subarray(offset * 2, (offset + rangeUnits) * 2);
    const expectedHash = crypto.createHash('sha256').update(bytes).digest('hex');
    if (value.length !== rangeUnits) throw new Error('worker length mismatch');
    const actualHash = crypto.createHash('sha256').update(value, 'utf16le').digest('hex');
    if (actualHash !== expectedHash) throw new Error('worker hash mismatch');
    for (const sample of [0, 1, Math.floor(rangeUnits / 2), rangeUnits - 1]) {
      if (value.charCodeAt(sample) !== bytes.readUInt16LE(sample * 2)) {
        throw new Error('worker char mismatch');
      }
    }
    return value;
  }

  async function gcWorker() {
    if (typeof global.gc !== 'function') return false;
    for (let pass = 0; pass < 8; pass += 1) {
      global.gc();
      await new Promise((resolve) => setImmediate(resolve));
    }
    return true;
  }

  parentPort.on('message', async (message) => {
    try {
      if (message.type === 'message-check') {
        const value = message.value;
        if (typeof value !== 'string' || value.length !== message.length) {
          throw new Error('worker postMessage length/type mismatch');
        }
        for (const [index, expected] of message.samples) {
          if (value.charCodeAt(index) !== expected) throw new Error('worker postMessage char mismatch');
        }
        parentPort.postMessage({ type: 'message-checked', workerId, length: value.length });
      } else if (message.type === 'drop') {
        strings = null;
        addon.close(handle);
        handle = null;
        const gcAvailable = await gcWorker();
        parentPort.postMessage({ type: 'dropped', workerId, gcAvailable });
        parentPort.removeAllListeners('message');
        parentPort.close();
      } else if (message.type === 'check-after-unlink') {
        const value = makeRange(0);
        const probe = value.slice(0, 16);
        if (probe.length !== 16) throw new Error('worker unlinked slice mismatch');
        strings.push(value);
        parentPort.postMessage({ type: 'unlink-checked', workerId, probeLength: probe.length });
      } else {
        throw new Error('worker unknown message');
      }
    } catch (error) {
      parentPort.postMessage({ type: 'worker-error', workerId, message: String(error && error.message) });
    }
  });

  for (let index = 0; index < workerData.stringCount; index += 1) {
    strings.push(makeRange(index));
  }
  const fromStringSource = fileBuffer.subarray(0, 8192).toString('utf16le');
  const converted = addon.fromString(fromStringSource);
  if (
    converted.length !== 4096 ||
    converted.charCodeAt(0) !== fileBuffer.readUInt16LE(0) ||
    converted.charCodeAt(4095) !== fileBuffer.readUInt16LE(8190)
  ) {
    throw new Error('worker fromString mismatch');
  }
  strings.push(converted);
  parentPort.postMessage({
    type: 'ready',
    workerId,
    stringsCreated: strings.length,
    gcAvailable: typeof global.gc === 'function',
  });
} else {
  const results = {
    suite: 'workers',
    ok: false,
    node: process.versions.node,
    napi: process.versions.napi,
    workers: 0,
    workers_ready: 0,
    strings_created: 0,
    message_checks: 0,
    graceful_drops: 0,
    terminated_with_live_strings: 0,
    unlink_while_mapped: false,
    global_final: null,
    error: null,
  };

  function waitForMessage(worker, predicate, timeoutMs = 30000) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        cleanup();
        reject(new Error('worker message timeout'));
      }, timeoutMs);
      function onMessage(message) {
        if (message.type === 'worker-error') {
          cleanup();
          reject(new Error(`worker error: ${message.message}`));
          return;
        }
        if (predicate(message)) {
          cleanup();
          resolve(message);
        }
      }
      function onExit(code) {
        cleanup();
        reject(new Error(`worker exited before expected message (code ${code})`));
      }
      function cleanup() {
        clearTimeout(timer);
        worker.off('message', onMessage);
        worker.off('exit', onExit);
      }
      worker.on('message', onMessage);
      worker.on('exit', onExit);
    });
  }

  async function run() {
    const dir = makePrivateDir();
    let exitCode = 0;
    try {
      const rangeUnits = 8192;
      const totalUnits = 131072;
      const units = new Array(totalUnits);
      for (let i = 0; i < totalUnits; i += 1) {
        if (i % 6553 === 0) units[i] = 0xd800;
        else if (i % 8191 === 0) units[i] = 0xdc00;
        else units[i] = 0x4e00 + ((i * 17 + 3) % 500);
      }
      const backing = path.join(dir, 'workers.bin');
      writeBacking(backing, units, 0o400);
      const addon = loadAddon();
      const handle = addon.open(backing);
      const mainStrings = [];
      for (let i = 0; i < 4; i += 1) {
        mainStrings.push(addon.external(handle, i * 1000, 4096));
      }

      const workerCount = 4;
      results.workers = workerCount;
      const workers = [];
      const exitPromises = [];
      for (let workerId = 0; workerId < workerCount; workerId += 1) {
        const worker = new Worker(__filename, {
          workerData: {
            filePath: backing,
            workerId,
            stringCount: 12,
            rangeUnits,
          },
        });
        workers.push(worker);
        exitPromises.push(new Promise((resolve) => worker.once('exit', resolve)));
        const ready = await waitForMessage(worker, (message) => message.type === 'ready');
        results.workers_ready += 1;
        results.strings_created += ready.stringsCreated;
      }

      let messageValue = mainStrings[0];
      const samples = [[0, messageValue.charCodeAt(0)], [4095, messageValue.charCodeAt(4095)]];
      const checkedPromise = waitForMessage(workers[0], (message) => message.type === 'message-checked');
      workers[0].postMessage({
        type: 'message-check',
        value: messageValue,
        length: messageValue.length,
        samples,
      });
      const checked = await checkedPromise;
      if (checked.length !== messageValue.length) throw new Error('worker message length check failed');
      results.message_checks += 1;

      messageValue = null;
      // Verify all workers still read after the private backing is unlinked.
      fs.unlinkSync(backing);
      for (const worker of workers) {
        const pending = waitForMessage(worker, (message) => message.type === 'unlink-checked');
        worker.postMessage({ type: 'check-after-unlink' });
        const reply = await pending;
        if (reply.probeLength !== 16) throw new Error('worker unlinked probe failed');
      }
      results.unlink_while_mapped = true;

      // Close the main handle while workers and main strings keep mappings alive.
      addon.close(handle);
      let closedThrew = false;
      try {
        addon.external(handle, 0, 1);
      } catch (_) {
        closedThrew = true;
      }
      if (!closedThrew) throw new Error('closed handle did not throw');
      if (mainStrings[1].length !== 4096) throw new Error('main string survived close');
      const mainProbe = mainStrings[1].charCodeAt(100);
      if (mainProbe !== units[1100]) throw new Error('main string content after close');

      // Gracefully drop strings and GC in two workers.
      for (const worker of [workers[1], workers[2]]) {
        const dropped = waitForMessage(worker, (message) => message.type === 'dropped');
        worker.postMessage({ type: 'drop' });
        await dropped;
        results.graceful_drops += 1;
      }
      // Terminate two workers while their external strings are still live.
      await Promise.all([workers[0].terminate(), workers[3].terminate()]);
      results.terminated_with_live_strings += 2;
      // Wait for all workers, including graceful workers, to exit.
      await Promise.all(exitPromises);

      mainStrings.length = 0;
      await forceGc(12);
      let finalStats = parseStats(addon.global_stats());
      for (let attempt = 0; attempt < 30 && finalStats.live_backings !== 0; attempt += 1) {
        await forceGc(4);
        finalStats = parseStats(addon.global_stats());
      }
      results.global_final = finalStats;
      if (finalStats.open_handles !== 0) throw new Error('handles remain open');
      if (finalStats.mapped_bytes !== 0) throw new Error('mapped bytes remain after finalization');
      if (finalStats.live_backings !== 0) throw new Error('backing remains alive after finalization');
      if (finalStats.live_external !== 0) throw new Error('live external refs remain');
      if (finalStats.unmapped_backings < 1) throw new Error('backing was never unmapped');
      results.ok = true;
      process.stdout.write(
        `workers ok: ${results.workers_ready} ready, ${results.strings_created} worker strings, ` +
          `${results.graceful_drops} graceful, ${results.terminated_with_live_strings} terminated\n`,
      );
    } catch (error) {
      exitCode = 1;
      results.error = {
        name: error && error.name,
        message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
      };
      process.stderr.write(`workers FAILED: ${error && error.stack ? error.stack : error}\n`);
    } finally {
      try {
        fs.rmSync(dir, { recursive: true, force: true });
      } catch (_) {
        // Best-effort cleanup.
      }
    }
    writeJsonIfRequested(process.argv, results);
    process.exitCode = exitCode;
  }

  run();
}
