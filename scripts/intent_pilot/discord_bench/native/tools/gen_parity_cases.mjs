#!/usr/bin/env node
// Oracle parity case generator (verification tooling only; NOT part of any measured process).
// Replicates ../channel/src/verify.mjs case generation exactly and renders every case with
// the independent JS reference (channel/src/reference.mjs) to emit JSONL expectations.
// Usage: node tools/gen_parity_cases.mjs [--corpus dir] [--out file]
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { createHash } from 'node:crypto';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const CHANNEL = path.resolve(HERE, '..', '..', 'channel');

function arg(name, fallback) {
  const i = process.argv.indexOf(name);
  return i !== -1 && i + 1 < process.argv.length ? process.argv[i + 1] : fallback;
}

const corpusDir = path.resolve(arg('--corpus', path.join(CHANNEL, 'src', 'corpus', 'corpus')));
const outPath = path.resolve(arg('--out', path.join(HERE, '..', 'results', 'work', 'parity_cases.jsonl')));
const ref = await import(pathToFileURL(path.join(CHANNEL, 'src', 'reference.mjs')).href);
const prng = await import(pathToFileURL(path.join(CHANNEL, 'src', 'shared', 'prng.mjs')).href);

const sha256Hex = (s) => createHash('sha256').update(s, 'utf8').digest('hex');
const refImpl = ref.createReference(corpusDir);
const infos = refImpl.channelInfo().map((c) => ({ id: c.id, messages: c.messages, rows: c.totalRows }));

const caseSpecs = [];
const rng = new prng.Rng(0xca5e5eed);
const addCase = (channel, scrollLine, rows, cols, tag) => {
  const ci = infos.find((c) => c.id === channel);
  if (scrollLine < 0 || scrollLine >= ci.rows) return;
  caseSpecs.push({ channel, scrollLine, rows, cols, tag });
};
for (const ci of infos) {
  const rowsChoices = [30, 36, 40];
  const colChoices = [24, 40, 64, 72, 80, 120];
  for (const cols of colChoices) {
    const rows = rowsChoices[(cols + ci.id.length) % rowsChoices.length];
    const fixed = [0, 1, 7, 35, 36, rows - 1, Math.floor(ci.rows * 0.25), Math.floor(ci.rows * 0.5), Math.floor(ci.rows * 0.75), ci.rows - rows, ci.rows - 2, ci.rows - 1];
    for (const s of fixed) addCase(ci.id, s, rows, cols, 'grid-fixed');
    for (let k = 0; k < 4; k++) addCase(ci.id, rng.int(ci.rows), rows, cols, 'grid-random');
  }
  const shapes = [[36, 40], [30, 64], [40, 120], [24, 32], [36, 80]];
  let shape = 0;
  for (let s = 0; s < ci.rows; s += 17) {
    const [rows, cols] = shapes[shape++ % shapes.length];
    addCase(ci.id, s, rows, cols, 'stride17');
  }
}
const zoo = infos.find((c) => c.id === 'unicode-zoo');
for (let s = 0; s < zoo.rows; s++) addCase('unicode-zoo', s, 24, 48, 'unicode-exhaustive');

fs.mkdirSync(path.dirname(outPath), { recursive: true });
const fd = fs.openSync(outPath, 'w');
let textBytes = 0;
let lineBuf = '';
for (let i = 0; i < caseSpecs.length; i++) {
  const c = caseSpecs[i];
  const r = refImpl.renderViewport(c.channel, c.scrollLine, c.rows, c.cols);
  const rec = {
    ...c,
    textSha256: sha256Hex(r.text),
    metricsSha256: sha256Hex(JSON.stringify(r.metrics)),
    textBytes: Buffer.byteLength(r.text, 'utf8'),
  };
  textBytes += rec.textBytes;
  lineBuf += JSON.stringify(rec) + '\n';
  if (lineBuf.length > 1 << 20) { fs.writeSync(fd, lineBuf); lineBuf = ''; }
}
fs.writeSync(fd, lineBuf);
fs.closeSync(fd);
const tags = {};
const byChannel = {};
for (const c of caseSpecs) {
  tags[c.tag] = (tags[c.tag] || 0) + 1;
  byChannel[c.channel] = (byChannel[c.channel] || 0) + 1;
}
process.stdout.write(JSON.stringify({ cases: caseSpecs.length, tags, byChannel, textBytes, outPath }) + '\n');
