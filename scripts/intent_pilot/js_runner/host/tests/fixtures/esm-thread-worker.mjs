import {
  parentPort,
  workerData,
  isMainThread,
  threadId,
} from 'node:worker_threads';

parentPort.postMessage({
  value: workerData.value,
  squared: workerData.value ** 2,
  isMain: isMainThread,
  threadId,
  execPathMatches: process.execPath === workerData.expectedExecPath,
});
