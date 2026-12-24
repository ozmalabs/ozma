// Local control: Node owns the pager, or stays resident as a forwarding host.
'use strict';
const {spawn} = require('node:child_process');
const {createInterface} = require('node:readline');
if (process.argv[2] === 'forward') {
  const worker = spawn(process.argv[3], [], {stdio: ['pipe', 'pipe', 'inherit']});
  process.stdin.pipe(worker.stdin);
  worker.stdout.pipe(process.stdout);
  worker.on('exit', code => { process.exitCode = code ?? 1; });
} else {
  let page = 1, total = 1;
  const commands = createInterface({input: process.stdin});
  commands.on('line', line => {
    const cmd = JSON.parse(line);
    let callback = null;
    if (cmd.action === 'render') {
      total = Math.max(1, Math.floor(cmd.total));
      page = Math.max(1, Math.min(total, Math.floor(cmd.page)));
    } else if (cmd.action === 'next' && page < total) callback = ++page;
    else if (cmd.action === 'prev' && page > 1) callback = --page;
    process.stdout.write(JSON.stringify({mode: 'native', page, total,
      status: `Page ${page} of ${total}`, prev_disabled: page === 1,
      next_disabled: page === total, callback}) + '\n');
  });
}
