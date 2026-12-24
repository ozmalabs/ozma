import fs from 'node:fs';

const mode = process.argv[2];
const out = (text) => fs.writeSync(1, text);
const err = (text) => fs.writeSync(2, text);

if (mode === 'exit-code') {
  out('out\n');
  err('err\n');
  process.exit(Number(process.argv[3] ?? 7));
} else if (mode === 'exit-code-property') {
  process.exitCode = Number(process.argv[3] ?? 9);
  out('set-exit-code\n');
} else if (mode === 'throw') {
  throw new Error('gate-boom');
} else if (mode === 'unhandled-rejection') {
  Promise.reject(new Error('gate-rejection'));
} else if (mode === 'handler') {
  const sig = process.argv[3] ?? 'SIGINT';
  process.on(sig, () => {
    out(`signal:${sig}\n`);
    process.exit(Number(process.argv[4] ?? 42));
  });
  out('ready\n');
  setInterval(() => {}, 1000);
} else if (mode === 'default') {
  out('ready\n');
  setInterval(() => {}, 1000);
} else {
  err(`unknown mode ${mode}\n`);
  process.exit(64);
}
