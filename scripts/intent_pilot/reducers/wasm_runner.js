'use strict';
// Node host for the direct wasm32 reducer. Usage:
//   node wasm_runner.js build/reducer.wasm input.txt [--bench N]
// The module owns static input/output buffers; this host copies UTF-8 bytes in
// and copies the returned output length out. No imports are provided.
const fs = require('fs');

const args = process.argv.slice(2);
const wasmPath = args[0];
const file = args[1];
if (!wasmPath || !file) {
  console.error('usage: node wasm_runner.js <reducer.wasm> <input> [--bench N]');
  process.exit(2);
}
let bench = 0;
if (args[2] === '--bench') {
  bench = Number(args[3]);
  if (!Number.isInteger(bench) || bench < 1) { console.error('bad --bench count'); process.exit(2); }
}
if (typeof WebAssembly !== 'object') {
  console.error('WebAssembly is unavailable in this Node runtime');
  process.exit(3);
}

const bytes = fs.readFileSync(wasmPath);
const inputBytes = fs.readFileSync(file);
const wasmModule = new WebAssembly.Module(bytes);
const instance = new WebAssembly.Instance(wasmModule, {});
const { memory, input_ptr: inputPtr, input_cap: inputCap, output_ptr: outputPtr, run } = instance.exports;
if (!(memory instanceof WebAssembly.Memory)) throw new Error('missing exported memory');
const cap = inputCap();
if (inputBytes.length > cap) throw new Error(`input ${inputBytes.length} exceeds wasm cap ${cap}`);
const decoder = new TextDecoder('utf-8');

function runOnce() {
  new Uint8Array(memory.buffer, inputPtr(), inputBytes.length).set(inputBytes);
  const len = run(inputBytes.length);
  if (len === 0xffffffff || len > memory.buffer.byteLength) {
    throw new Error('wasm reducer failed: ' + decoder.decode(new Uint8Array(memory.buffer, outputPtr(), 256)));
  }
  return decoder.decode(new Uint8Array(memory.buffer, outputPtr(), len));
}

if (bench) {
  let out = '';
  const start = process.hrtime.bigint();
  for (let i = 0; i < bench; i++) out = runOnce();
  const ns = process.hrtime.bigint() - start;
  process.stderr.write(`bench_ns=${ns} iterations=${bench}\n`);
  process.stdout.write(out);
} else {
  process.stdout.write(runOnce());
}
