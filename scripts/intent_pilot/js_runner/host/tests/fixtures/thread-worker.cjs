const {
  parentPort,
  workerData,
  isMainThread,
  threadId,
} = require('node:worker_threads');

if (isMainThread) {
  throw new Error('worker fixture loaded on main thread');
}

parentPort.postMessage({
  echo: workerData.value,
  doubled: workerData.value * 2,
  threadId,
  isMain: isMainThread,
  execPathMatches: process.execPath === workerData.expectedExecPath,
  argv0Matches: process.argv[0] === process.execPath,
});
