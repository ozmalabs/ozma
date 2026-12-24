'use strict';
// Node runner for the pure JS reducer. Usage: node js_runner.js input.txt [--bench N]
const fs = require('fs');
const { reduce } = require('./reducer.js');

const args = process.argv.slice(2);
const file = args[0];
if (!file) { console.error('usage: node js_runner.js <input> [--bench N]'); process.exit(2); }
const input = fs.readFileSync(file, 'utf8');
let bench = 0;
if (args[1] === '--bench') {
  bench = Number(args[2]);
  if (!Number.isInteger(bench) || bench < 1) { console.error('bad --bench count'); process.exit(2); }
}
if (bench) {
  let out = '';
  const start = process.hrtime.bigint();
  for (let i = 0; i < bench; i++) out = reduce(input);
  const ns = process.hrtime.bigint() - start;
  process.stderr.write(`bench_ns=${ns} iterations=${bench}\n`);
  process.stdout.write(out);
} else {
  process.stdout.write(reduce(input));
}
