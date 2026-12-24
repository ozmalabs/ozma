const { WASI } = require('node:wasi');
const { readFileSync } = require('node:fs');
const wasi = new WASI({version: 'preview1', args: [], env: {}, preopens: {}, returnOnExit: true});
const mod = new WebAssembly.Module(readFileSync(process.argv[2]));
const instance = new WebAssembly.Instance(mod, {wasi_snapshot_preview1: wasi.wasiImport});
process.exitCode = wasi.start(instance);
