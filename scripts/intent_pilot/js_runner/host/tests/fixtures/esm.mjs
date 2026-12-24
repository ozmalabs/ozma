import def, { answer } from './esm-dep.mjs';
import cjs from './cjs-dep.cjs';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import fs from 'node:fs';

const require = createRequire(import.meta.url);
const cjsRequired = require('./cjs-dep.cjs');
const dynamic = await import('./esm-dep.mjs');
const data = JSON.parse(
  await Promise.resolve(
    fs.readFileSync(new URL('./data.json', import.meta.url), 'utf8')
  )
);

console.log(
  JSON.stringify({
    def,
    answer,
    cjs,
    cjsRequired,
    dynamicAnswer: dynamic.answer,
    data,
    urlProtocol: new URL(import.meta.url).protocol,
    filename: path.basename(fileURLToPath(import.meta.url)),
    hasRequire: typeof require === 'function',
  })
);
