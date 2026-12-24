#!/usr/bin/env node
// Lightweight dependency-free lint: syntax check (node --check), style rules, relative
// import resolution, corpus digest verification, JSON validity. Usage: node tools/lint.mjs
import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createHash } from 'node:crypto';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, '..');
const problems = [];
let filesChecked = 0;
let linesChecked = 0;

function walk(dir, out) {
  if (!fs.existsSync(dir)) return;
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, ent.name);
    if (ent.isDirectory()) {
      if (p === path.join(ROOT, 'src', 'corpus', 'corpus')) continue;
      walk(p, out);
    } else if (ent.name.endsWith('.mjs')) out.push(p);
  }
}

const files = [];
walk(path.join(ROOT, 'src'), files);
walk(path.join(ROOT, 'tests'), files);
walk(path.join(ROOT, 'tools'), files);
files.sort();

for (const file of files) {
  filesChecked++;
  const rel = path.relative(ROOT, file);
  const text = fs.readFileSync(file, 'utf8');
  const chk = spawnSync(process.execPath, ['--check', file], { encoding: 'utf8' });
  if (chk.status !== 0) problems.push(`${rel}: node --check failed: ${(chk.stderr || '').trim().split('\n').slice(0, 3).join(' | ')}`);
  if (!text.endsWith('\n')) problems.push(`${rel}: missing final newline`);
  if (text.endsWith('\n\n')) problems.push(`${rel}: more than one trailing newline`);
  if (text.includes('\r')) problems.push(`${rel}: contains CR`);
  if (text.includes('\t')) problems.push(`${rel}: contains tab characters`);
  if (new RegExp('TO' + 'DO|FIX' + 'ME').test(text)) problems.push(`${rel}: contains unfinished-task marker`);
  const lines = text.split('\n');
  linesChecked += lines.length;
  for (let i = 0; i < lines.length; i++) {
    const ln = lines[i];
    if (/[ ]+$/.test(ln)) problems.push(`${rel}:${i + 1}: trailing whitespace`);
    if (ln.length > 420) problems.push(`${rel}:${i + 1}: line too long (${ln.length} > 420)`);
    if (rel.startsWith('src' + path.sep) && /^\s*console\.log\(/.test(ln)) problems.push(`${rel}:${i + 1}: console.log in src (use process.stdout.write)`);
    const m = /^\s*import\s+[^'"]*from\s+['"](\.[^'"]+)['"]/.exec(ln);
    if (m) {
      const target = path.resolve(path.dirname(file), m[1]);
      if (!fs.existsSync(target)) problems.push(`${rel}:${i + 1}: unresolved import ${m[1]}`);
    }
  }
}

// JSON validity + corpus digest consistency.
const manifestPath = path.join(ROOT, 'src', 'corpus', 'corpus', 'manifest.json');
const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
const corpusDir = path.dirname(manifestPath);
for (const f of ['messages.jsonl', 'channels.json', 'users.json']) {
  const actual = createHash('sha256').update(fs.readFileSync(path.join(corpusDir, f))).digest('hex');
  if (actual !== manifest.sha256[f]) problems.push(`corpus: ${f} sha256 does not match manifest`);
}
if (!Number.isInteger(manifest.seed.decimal) || manifest.messages < 5000) problems.push('corpus: manifest seed/count invalid');
for (const rel of ['package.json', 'results/parity.json', 'results/expected.json', 'results/report.json']) {
  const p = path.join(ROOT, rel);
  if (!fs.existsSync(p)) { problems.push(`${rel}: missing`); continue; }
  try { JSON.parse(fs.readFileSync(p, 'utf8')); } catch (err) { problems.push(`${rel}: invalid JSON: ${err.message}`); }
}

process.stdout.write(`lint: ${filesChecked} mjs files, ${linesChecked} lines checked, ${problems.length} problem(s)\n`);
for (const p of problems) process.stderr.write(`- ${p}\n`);
if (problems.length > 0) process.exit(1);
