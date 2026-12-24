'use strict';
// Explicit shared-host control: the Node owner stays alive to forward the stream.
const {spawn} = require('node:child_process');
const child = spawn(process.argv[2], [], {stdio: ['pipe', 'pipe', 'inherit']});
child.stdout.pipe(process.stdout);
process.stdin.pipe(child.stdin);
child.on('exit', code => {process.exitCode = code ?? 1;});
