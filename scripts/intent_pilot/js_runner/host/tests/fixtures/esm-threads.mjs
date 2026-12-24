import { Worker } from 'node:worker_threads';

const worker = new Worker(new URL('./esm-thread-worker.mjs', import.meta.url), {
  workerData: { value: 6, expectedExecPath: process.execPath },
});

const message = await new Promise((resolve, reject) => {
  let value;
  worker.once('message', (msg) => {
    value = msg;
  });
  worker.once('error', reject);
  worker.once('exit', (code) => {
    if (code !== 0) reject(new Error(`worker exited with ${code}`));
    else resolve(value);
  });
});

console.log(JSON.stringify(message));
