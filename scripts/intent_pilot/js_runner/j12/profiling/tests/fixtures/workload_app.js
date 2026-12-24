'use strict';

// Synthetic J12 preload test workload. It contains prompt/source sentinels to
// prove that the preload aggregate does not retain JS source, paths or prompts.
const crypto = require('node:crypto');

const secret_js_text = 'DO_NOT_LEAK_SOURCE';
const secretPrompt = 'CTXMARK_SECRET_PROMPT_DO_NOT_LEAK';

function secretFunctionName(values) {
  let total = 0;
  for (let i = 0; i < values.length; i += 1) {
    const parsed = JSON.parse(values[i]);
    total += parsed.alpha.length + parsed.i;
  }
  return total;
}

function stringAndRegexWork(text) {
  let acc = 0;
  for (let i = 0; i < 4000; i += 1) {
    const parts = text.slice(0, 100 + (i % 50)).split(',');
    const joined = parts.map((part) => part.trim()).join('-');
    if (/^[a-z0-9-]+$/i.test(joined)) acc += joined.length;
  }
  return acc;
}

function bufferAndNativeWork() {
  const digest = crypto.createHash('sha256');
  const buf = Buffer.alloc(32768);
  for (let i = 0; i < 250; i += 1) {
    buf.fill(i % 251);
    digest.update(buf);
  }
  return digest.digest('hex').length;
}

function objectAndArrayWork() {
  const arr = [];
  for (let i = 0; i < 3000; i += 1) arr.push({ i, label: 'row-' + i, nested: { ok: true } });
  const text = JSON.stringify(arr);
  const back = JSON.parse(text);
  back.sort((a, b) => a.i - b.i);
  return back.length;
}

function firstPhase() {
  const values = [];
  for (let i = 0; i < 1200; i += 1) values.push('{"i":' + i + ',"alpha":"abcdef"}');
  let acc = 0;
  acc += secretFunctionName(values);
  acc += stringAndRegexWork('a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,q,r,s,t,u,v,w,x,y,z');
  acc += bufferAndNativeWork();
  acc += objectAndArrayWork();
  return acc;
}

function secondPhase() {
  let acc = 0;
  for (let i = 0; i < 1500; i += 1) {
    const obj = { i, code: 'CODE_' + (i % 97), list: [i, i + 1, i + 2] };
    const encoded = JSON.stringify(obj);
    const decoded = JSON.parse(encoded);
    acc += decoded.list.length + decoded.code.length;
  }
  acc += stringAndRegexWork('one,two,three,four,five,six,seven,eight,nine,ten');
  return acc;
}

const before = firstPhase();
if (typeof global.gc === 'function') global.gc();
process.stdout.write('CTXMARK_SECRET_PROMPT_DO_NOT_LEAK\n');
process.stdout.write('ENDREPLY0000\n');
setTimeout(() => {
  const after = secondPhase();
  if (typeof global.gc === 'function') global.gc();
  process.stdout.write('ENDREPLY0001\n');
  // Keep the synthetic sentinels referenced until exit.
  const keep = secret_js_text.length + secretPrompt.length + before + after;
  if (keep < 0) process.stdout.write(String(keep));
}, 300);
