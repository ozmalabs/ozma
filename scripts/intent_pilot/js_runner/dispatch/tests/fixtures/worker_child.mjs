import path from 'node:path';
import { isMainThread, parentPort } from 'node:worker_threads';

parentPort.postMessage({
  isMainThread,
  basename: path.basename('/worker/a/b'),
  dirname: path.dirname('//worker/a/b'),
});
