import path from 'node:path';
import { Worker, isMainThread } from 'node:worker_threads';

if (!isMainThread) {
  throw new Error('worker_entry loaded as worker');
}

const parentResult = {
  basename: path.basename('/parent/a/b'),
  dirname: path.dirname('//parent/a/b'),
};
const worker = new Worker(new URL('./worker_child.mjs', import.meta.url));
worker.on('message', (message) => {
  process.stdout.write(
    JSON.stringify({ parentResult, workerResult: message }) + '\n'
  );
});
worker.on('error', (error) => {
  process.stderr.write(String(error && error.stack) + '\n');
  process.exitCode = 1;
});
