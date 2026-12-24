const path = require('node:path');
const { fork } = require('node:child_process');

const parent = {
  basename: path.basename('/parent/a/b'),
  dirname: path.dirname('//parent/a/b'),
};
const child = fork(require('node:path').join(__dirname, 'fork_child.cjs'));
child.on('message', (message) => {
  process.stdout.write(
    JSON.stringify({ parent, child: { basename: message.basename, dirname: message.dirname } }) +
      '\n'
  );
  child.disconnect();
});
child.on('error', (error) => {
  process.stderr.write(String(error && error.stack) + '\n');
  process.exitCode = 1;
});
