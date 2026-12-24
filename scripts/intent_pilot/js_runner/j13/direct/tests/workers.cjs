'use strict';

const { Worker, isMainThread, parentPort, workerData } = require('worker_threads');
const {
  loadAddon,
  parseStats,
  writeJsonIfRequested,
  forceGc,
} = require('./common.cjs');

function stockJoinReply(turn, lines) {
  const parts = new Array(lines);
  for (let j = 0; j < lines; j += 1) {
    parts[j] = `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  return `\`\`\`ts\n${parts.join('')}\`\`\`\nENDREPLY${String(turn).padStart(4, '0')}`;
}

if (!isMainThread) {
  const addon = loadAddon();
  const workerId = workerData.workerId;
  const count = workerData.count;
  const lines = workerData.lines;
  let strings = [];
  let totalBytes = 0;
  for (let index = 0; index < count; index += 1) {
    const turn = (workerId * 113 + index * 7) % 10000;
    const value = addon.reply(turn, lines);
    const expected = stockJoinReply(turn, lines);
    if (value !== expected || value.length !== expected.length) {
      throw new Error(`worker ${workerId} reply mismatch`);
    }
    strings.push(value);
    totalBytes += value.length;
  }
  parentPort.postMessage({
    type: 'ready',
    workerId,
    count,
    totalBytes,
    gcAvailable: typeof global.gc === 'function',
  });

  parentPort.on('message', async (message) => {
    try {
      if (message.type === 'message-check') {
        const expected = stockJoinReply(message.turn, message.lines);
        if (message.value !== expected) throw new Error('worker postMessage mismatch');
        parentPort.postMessage({ type: 'message-checked', workerId, length: message.value.length });
      } else if (message.type === 'send-back') {
        const turn = (workerId * 113) % 10000;
        parentPort.postMessage({
          type: 'sent-back',
          workerId,
          turn,
          lines,
          value: strings[0],
        });
      } else if (message.type === 'drop') {
        strings = null;
        if (typeof global.gc === 'function') {
          for (let pass = 0; pass < 8; pass += 1) {
            global.gc();
            await new Promise((resolve) => setImmediate(resolve));
          }
        }
        parentPort.postMessage({ type: 'dropped', workerId, gcAvailable: typeof global.gc === 'function' });
        parentPort.removeAllListeners('message');
        parentPort.close();
      } else {
        throw new Error('worker unknown message');
      }
    } catch (error) {
      parentPort.postMessage({ type: 'worker-error', workerId, message: String(error && error.message) });
    }
  });
} else {
  const addon = loadAddon();
  const results = {
    suite: 'workers',
    ok: false,
    node: process.versions.node,
    napi: process.versions.napi,
    workers: 4,
    workers_ready: 0,
    main_replies: 0,
    worker_replies: 0,
    cross_isolate_checks: 0,
    graceful_drops: 0,
    terminated_with_live_strings: 0,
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

  async function main() {
    const workerCount = 4;
    const perWorker = 24;
    const lines = 20;
    function makeMainReplies(count) {
      const replies = new Array(count);
      let bytes = 0;
      for (let turn = 0; turn < count; turn += 1) {
        const value = addon.reply(turn, 10);
        if (value !== stockJoinReply(turn, 10)) throw new Error('main reply mismatch');
        replies[turn] = value;
        bytes += value.length;
      }
      return { replies, bytes };
    }
    const mainSet = makeMainReplies(16);
    let mainReplies = mainSet.replies;
    const mainBytes = mainSet.bytes;
    results.main_replies = mainReplies.length;

    const workers = [];
    const exitPromises = [];
    let workerBytes = 0;
    for (let workerId = 0; workerId < workerCount; workerId += 1) {
      const worker = new Worker(__filename, {
        workerData: { workerId, count: perWorker, lines },
      });
      workers.push(worker);
      exitPromises.push(new Promise((resolve) => worker.once('exit', resolve)));
      const ready = await waitForMessage(worker, (message) => message.type === 'ready');
      results.workers_ready += 1;
      results.worker_replies += ready.count;
      workerBytes += ready.totalBytes;
    }
    const expectedBytes = mainBytes + workerBytes;
    const expectedStrings = mainReplies.length + workerCount * perWorker;
    const live = parseStats(addon.stats());
    if (live.live_strings !== expectedStrings) throw new Error('cross-isolate live_strings mismatch');
    if (live.live_bytes !== expectedBytes) throw new Error('cross-isolate live_bytes mismatch');

    // Main external reply -> worker.
    const mainTurn = 7;
    let mainValue = addon.reply(mainTurn, 30);
    const expectedMain = stockJoinReply(mainTurn, 30);
    const checkedPromise = waitForMessage(workers[0], (message) => message.type === 'message-checked');
    workers[0].postMessage({ type: 'message-check', turn: mainTurn, lines: 30, value: mainValue });
    const checked = await checkedPromise;
    if (checked.length !== expectedMain.length) throw new Error('postMessage length mismatch');
    mainValue = null;
    results.cross_isolate_checks += 1;
    // Worker external reply -> main.
    const sendPromise = waitForMessage(workers[1], (message) => message.type === 'sent-back');
    workers[1].postMessage({ type: 'send-back' });
    let sent = await sendPromise;
    if (sent.value !== stockJoinReply(sent.turn, sent.lines)) {
      throw new Error('worker->main reply mismatch');
    }
    sent = null;
    results.cross_isolate_checks += 1;

    // Graceful drop/GC in two workers.
    for (const worker of [workers[1], workers[2]]) {
      const dropped = waitForMessage(worker, (message) => message.type === 'dropped');
      worker.postMessage({ type: 'drop' });
      await dropped;
      results.graceful_drops += 1;
    }
    // Terminate two workers with live external strings.
    await Promise.all([workers[0].terminate(), workers[3].terminate()]);
    results.terminated_with_live_strings += 2;
    await Promise.all(exitPromises);

    mainReplies.length = 0;
    mainReplies = null;
    for (let pass = 0; pass < 40; pass += 1) {
      await forceGc(2);
      const stats = parseStats(addon.stats());
      if (stats.live_bytes === 0 && stats.live_strings === 0) break;
    }
    const finalStats = parseStats(addon.stats());
    results.global_final = finalStats;
    if (finalStats.live_bytes !== 0) throw new Error('live bytes remain after workers');
    if (finalStats.live_strings !== 0) throw new Error('live strings remain after workers');
    if (finalStats.total_released !== finalStats.total_generated) {
      throw new Error('released count does not match generated count');
    }
    if (finalStats.copied_events !== 0) throw new Error('engine copied events present');
    results.ok = true;
    process.stdout.write(
      `workers ok: ${results.workers_ready} ready, ${results.worker_replies} worker replies, ` +
        `${results.cross_isolate_checks} cross-isolate checks, ${results.graceful_drops} graceful, ` +
        `${results.terminated_with_live_strings} terminated; final live 0\n`,
    );
  }

  (async () => {
    let exitCode = 0;
    try {
      await main();
    } catch (error) {
      exitCode = 1;
      results.error = {
        name: error && error.name,
        message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
      };
      process.stderr.write(`workers FAILED: ${error && error.stack ? error.stack : error}\n`);
    }
    writeJsonIfRequested(process.argv, results);
    process.exitCode = exitCode;
  })();
}
