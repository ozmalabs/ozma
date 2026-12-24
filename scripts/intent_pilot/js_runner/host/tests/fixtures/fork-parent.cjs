const { fork } = require('node:child_process');
const path = require('node:path');

const child = fork(path.join(__dirname, 'fork-child.cjs'), ['alpha', 'two words'], {
  execArgv: ['--no-warnings'],
  stdio: ['ignore', 'pipe', 'pipe', 'ipc'],
});

let stdout = '';
let stderr = '';
let ready = null;
let pong = null;

child.stdout.on('data', (chunk) => {
  stdout += chunk;
});
child.stderr.on('data', (chunk) => {
  stderr += chunk;
});
child.on('message', (msg) => {
  if (msg && msg.type === 'ready') {
    ready = msg;
    child.send('ping');
  } else if (msg && msg.type === 'pong') {
    pong = msg;
  }
});
child.on('error', (error) => {
  console.error(error.stack || String(error));
  process.exitCode = 1;
});
child.on('close', (code, signal) => {
  const clean = (info) =>
    info
      ? {
          argv: info.argv,
          execArgv: info.execArgv,
          argv0MatchesExecPath: info.argv0MatchesExecPath,
          execPathMatchesParent: info.execPath === process.execPath,
          ipc: info.ipc,
        }
      : null;
  console.log(
    JSON.stringify({
      ready: clean(ready && ready.info),
      pong: clean(pong && pong.info),
      ppidMatches: Boolean(pong && pong.ppid === process.pid),
      stdout,
      stderr,
      exit: { code, signal },
    })
  );
});
