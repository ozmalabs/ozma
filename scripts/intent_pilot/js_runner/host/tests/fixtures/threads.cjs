const { Worker } = require('node:worker_threads');
const path = require('node:path');

function run(value) {
  return new Promise((resolve, reject) => {
    const worker = new Worker(path.join(__dirname, 'thread-worker.cjs'), {
      workerData: { value, expectedExecPath: process.execPath },
    });
    let message;
    worker.on('message', (msg) => {
      message = msg;
    });
    worker.on('error', reject);
    worker.on('exit', (code) => {
      if (code !== 0) {
        reject(new Error(`worker exited with ${code}`));
        return;
      }
      resolve(message);
    });
  });
}

(async () => {
  const shared = new SharedArrayBuffer(4);
  const view = new Int32Array(shared);
  const evalWorker = new Worker(
    `const { parentPort, workerData } = require('node:worker_threads');
     const v = new Int32Array(workerData);
     Atomics.add(v, 0, 5);
     parentPort.postMessage(Atomics.load(v, 0));`,
    { eval: true, workerData: shared }
  );
  const evalResult = await new Promise((resolve, reject) => {
    evalWorker.once('message', resolve);
    evalWorker.once('error', reject);
  });
  await new Promise((resolve, reject) => {
    evalWorker.once('exit', (code) => {
      if (code === 0) resolve();
      else reject(new Error(`eval worker exited with ${code}`));
    });
  });

  const results = await Promise.all([run(21), run(10)]);
  console.log(
    JSON.stringify({
      results,
      evalResult,
      sharedView: view[0],
      atomicsParity: view[0] === 5,
    })
  );
})().catch((error) => {
  console.error(error.stack || String(error));
  process.exit(1);
});
