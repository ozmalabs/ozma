process.stdout.write('child-stdout\n');
process.stderr.write('child-stderr\n');

const info = {
  argv: process.argv.slice(2),
  execArgv: process.execArgv,
  argv0MatchesExecPath: process.argv[0] === process.execPath,
  execPath: process.execPath,
  ipc: typeof process.send === 'function',
};

process.on('message', (msg) => {
  if (msg === 'ping') {
    process.send({ type: 'pong', info, ppid: process.ppid }, (err) => {
      if (err) {
        console.error(err);
        process.exitCode = 1;
      }
      process.disconnect();
    });
  }
});

process.send({ type: 'ready', info }, (err) => {
  if (err) {
    console.error(err);
    process.exitCode = 1;
  }
});
