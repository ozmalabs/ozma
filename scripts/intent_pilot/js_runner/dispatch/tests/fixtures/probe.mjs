import path, { basename, dirname } from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const cjs = require('path');

function errorNameMessage(fn) {
  try {
    fn();
    return 'no-error';
  } catch (error) {
    return `${error.name}:${error.message}`;
  }
}

const output = {
  b1: path.basename('/a/b/'),
  d1: path.dirname('//a/b'),
  b2: basename('///'),
  d2: dirname(''),
  b3: cjs.basename('/x/y.txt', '.txt'),
  d3: cjs.dirname('/a/b', 'extra'),
  b4: 'a/\ud800/b',
  b4result: (() => {
    const r = path.basename('a/\ud800/b');
    return [r.charCodeAt(0), r.charCodeAt(1), r.charCodeAt(2)];
  })(),
  d4result: (() => {
    const r = path.dirname('a/\ud800/b');
    return [r.charCodeAt(0), r.charCodeAt(1)];
  })(),
  e1: errorNameMessage(() => path.basename(1)),
  e2: errorNameMessage(() => path.dirname(null)),
  e3: errorNameMessage(() => new path.basename('/a')),
  e4: errorNameMessage(() => new path.dirname('/a')),
  lengths: [path.basename.length, path.dirname.length],
};
process.stdout.write(JSON.stringify(output) + '\n');
