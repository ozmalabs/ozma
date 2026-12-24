'use strict';

// Evaluate the independently authored JS kernel in Node.js only.
// Inputs arrive as JSON on stdin and are three-integer argument arrays.
const fs = require('node:fs');

if (process.argv.length !== 3) {
  console.error('usage: node node_eval.js <compute.js>');
  process.exit(2);
}

const source = fs.readFileSync(process.argv[2], 'utf8');
const inputs = JSON.parse(fs.readFileSync(0, 'utf8'));
if (!Array.isArray(inputs)) {
  throw new Error('inputs must be an array');
}
const kernel = new Function(source + '\nreturn mix;')();
if (typeof kernel !== 'function') {
  throw new Error('mix function missing');
}
const values = inputs.map((args) => {
  if (!Array.isArray(args) || args.length !== 3) {
    throw new Error('each input must have three integers');
  }
  const value = kernel(args[0], args[1], args[2]);
  if (!Number.isSafeInteger(value)) {
    throw new Error('non-safe-integer result: ' + value);
  }
  return value;
});
process.stdout.write(JSON.stringify({ engine: 'node ' + process.version, values: values }));
