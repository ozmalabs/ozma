'use strict';

const { Worker, isMainThread, parentPort, workerData } = require('worker_threads');
const {
  loadCopyAddon,
  parseStats,
  writeJsonIfRequested,
  forceGc,
  stockJoinReply,
} = require('../lib.cjs');

if (!isMainThread) {
  const copy = loadCopyAddon();
  const replies = [];
  let bytes = 0;
  for (let index = 0; index < workerData.count; index += 1) {
    const turn = workerData.turnStart + index;
    const value = copy.reply(turn, 100);
    if (value !== stockJoinReply(turn, 100)) throw new Error('worker content mismatch');
    const stats = parseStats(copy.stats());
    if (stats.live_box_bytes !== 0 || stats.live_box_strings !== 0) {
      throw new Error('worker Box was not released');
    }
    replies.push(value);
    bytes += value.length;
  }
  parentPort.postMessage({
    type: 'ready',
    workerId: workerData.workerId,
    count: replies.length,
    bytes,
    stats: parseStats(copy.stats()),
  });
  let sent = false;
  parentPort.on('message', (message) => {
    if (message.type === 'send-back') {
      parentPort.postMessage({
        type: 'sent-back',
        workerId: workerData.workerId,
        turn: workerData.turnStart,
        lines: 100,
        value: replies[0],
      });
      sent = true;
    }
  });
  void sent;
} else {
  const copy = loadCopyAddon();
  const results = {
    suite: 'workers',
    ok: false,
    workers: 2,
    workers_ready: 0,
    worker_replies: 0,
    main_replies: 0,
    cross_checks: 0,
    live_box_bytes_end: null,
    copy_calls_observed: null,
    error: null,
  };

  function waitFor(worker, predicate, timeoutMs = 30000) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        cleanup();
        reject(new Error('worker timeout'));
      }, timeoutMs);
      function onMessage(message) {
        if (message.type === 'error') {
          cleanup();
          reject(new Error(message.message));
          return;
        }
        if (predicate(message)) {
          cleanup();
          resolve(message);
        }
      }
      function onExit(code) {
        cleanup();
        reject(new Error(`worker exited early ${code}`));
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

  (async () => {
    let exitCode = 0;
    const workers = [];
    const exitPromises = [];
    try {
      for (let workerId = 0; workerId < 2; workerId += 1) {
        const worker = new Worker(__filename, {
          workerData: { workerId, turnStart: workerId * 100, count: 20 },
        });
        workers.push(worker);
        exitPromises.push(new Promise((resolve) => worker.once('exit', resolve)));
        const ready = await waitFor(worker, (message) => message.type === 'ready');
        results.workers_ready += 1;
        results.worker_replies += ready.count;
      }
      const sentPromise = waitFor(workers[0], (message) => message.type === 'sent-back');
      workers[0].postMessage({ type: 'send-back' });
      const sent = await sentPromise;
      if (sent.value !== stockJoinReply(sent.turn, sent.lines)) {
        throw new Error('worker->main reply mismatch');
      }
      results.cross_checks += 1;

      for (let turn = 0; turn < 5; turn += 1) {
        const value = copy.reply(turn, 100);
        if (value !== stockJoinReply(turn, 100)) throw new Error('main content mismatch');
        const stats = parseStats(copy.stats());
        if (stats.live_box_bytes !== 0 || stats.live_box_strings !== 0) {
          throw new Error('main Box was not released');
        }
        results.main_replies += 1;
      }
      workers.forEach((worker) => worker.postMessage({ type: 'done' }));
      // Workers have parentPort listeners; terminate after checks.
      await Promise.all(workers.map((worker) => worker.terminate()));
      await Promise.all(exitPromises);
      await forceGc(4);
      const finalStats = parseStats(copy.stats());
      results.live_box_bytes_end = finalStats.live_box_bytes;
      results.copy_calls_observed = finalStats.copy_calls;
      if (finalStats.live_box_bytes !== 0 || finalStats.live_box_strings !== 0) {
        throw new Error('live Box bytes remain after workers');
      }
      if (finalStats.total_released !== finalStats.total_generated) {
        throw new Error('copy release count mismatch');
      }
      results.ok = true;
      process.stdout.write(
        `workers ok: ${results.workers_ready} workers, ${results.worker_replies} worker + ` +
          `${results.main_replies} main replies, live Box 0, copy_calls ${finalStats.copy_calls}\n`,
      );
    } catch (error) {
      exitCode = 1;
      results.error = {
        name: error && error.name,
        message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
      };
      try {
        await Promise.all(workers.map((worker) => worker.terminate()));
      } catch (_) {
        // Best-effort cleanup.
      }
      process.stderr.write(`workers FAILED: ${error && error.stack ? error.stack : error}\n`);
    }
    writeJsonIfRequested(process.argv, results);
    process.exitCode = exitCode;
  })();
}
