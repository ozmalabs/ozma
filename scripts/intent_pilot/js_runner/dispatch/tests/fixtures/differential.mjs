import path from 'node:path';
import { basename as esmBasenameNode, dirname as esmDirnameNode, posix } from 'node:path';
import { basename as esmBasenameBare, dirname as esmDirnameBare } from 'path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const cjsPath = require('path');
const cjsNodePath = require('node:path');

function units(value) {
  if (typeof value !== 'string') return value;
  const out = [];
  for (let i = 0; i < value.length; i += 1) out.push(value.charCodeAt(i));
  return out;
}

function outcome(fn) {
  try {
    return { ok: units(fn()) };
  } catch (error) {
    return {
      error: {
        name: error && error.name,
        message: error && error.message,
        code: error && error.code,
      },
    };
  }
}

const strings = [
  '',
  '/',
  '//',
  '///',
  '////',
  'a',
  '/a',
  'a/',
  '/a/',
  'a/b',
  'a//b',
  'a//b//',
  '//a',
  '///a',
  '////a',
  '//a/b',
  '///a/b',
  'a///b//',
  '.',
  '..',
  '../a',
  './a',
  'a/..',
  '/a/./',
  '\\',
  'a\\b',
  '/a\\b',
  'a b/c d',
  'a\nb/c\td',
  '\0',
  'a\0/b\0',
  'é/中文/😀',
  '\ud800',
  'a/\ud800',
  'a/\ud800/b',
  'a/\ud800/\udfff',
  '\udc00/\ud800',
  'x/y'.padEnd(4096, 'z'),
  '/'.repeat(4096),
  '/a/' + 'x'.repeat(4094),
  'x'.repeat(4097),
  '/'.repeat(4097),
];

const results = {
  basename: [],
  dirname: [],
  posixBasename: [],
  posixDirname: [],
};
for (const value of strings) {
  results.basename.push(outcome(() => path.basename(value)));
  results.dirname.push(outcome(() => path.dirname(value)));
  if (value.length <= 64) {
    results.posixBasename.push(outcome(() => posix.basename(value)));
    results.posixDirname.push(outcome(() => posix.dirname(value)));
  }
}

const basenameCalls = [
  ['/a/b.txt', '.txt'],
  ['/a/b.txt', '.md'],
  ['/a/b.txt', ''],
  ['a/b', '/b'],
  ['/', '/'],
  ['abc', 'abc'],
  ['a/b.txt', undefined],
  ['/a/b', '.txt', 'extra'],
  ['/a/b', 123],
];
const dirnameCalls = [
  ['/a/b', undefined],
  ['//a/b', undefined],
  ['/a/b', 'extra'],
  [undefined, undefined],
];
const basenameErrors = [
  [undefined],
  [null],
  [1],
  [true],
  [{}],
  [['a']],
  [Buffer.from('/a/b')],
  [new String('/a/b')],
  [Symbol('x')],
  [10n],
];
const dirnameErrors = [
  [undefined],
  [null],
  [1],
  [true],
  [{}],
  [['a']],
  [Buffer.from('/a/b')],
  [new String('/a/b')],
  [Symbol('x')],
  [10n],
];

const extras = {
  basenameSuffixes: basenameCalls.map((args) => outcome(() => path.basename(...args))),
  dirnameExtraArgs: dirnameCalls.map((args) => outcome(() => path.dirname(...args))),
  basenameErrors: basenameErrors.map((args) => outcome(() => path.basename(...args))),
  dirnameErrors: dirnameErrors.map((args) => outcome(() => path.dirname(...args))),
  newBasename: outcome(() => new path.basename('/a/b')),
  newDirname: outcome(() => new path.dirname('/a/b')),
  newAliasBasename: (() => {
    const b = path.basename;
    return outcome(() => new b('/a/b'));
  })(),
  newAliasDirname: (() => {
    const d = path.dirname;
    return outcome(() => new d('/a/b'));
  })(),
  esmNode: [
    outcome(() => esmBasenameNode('/esm/a/b/')),
    outcome(() => esmDirnameNode('//esm/a/b')),
  ],
  esmBare: [
    outcome(() => esmBasenameBare('/bare/a/b')),
    outcome(() => esmDirnameBare('///bare/a/b')),
  ],
  cjs: [
    outcome(() => cjsPath.basename('/cjs/a/b/')),
    outcome(() => cjsPath.dirname('//cjs/a/b')),
    outcome(() => cjsNodePath.basename('///')),
    outcome(() => cjsNodePath.dirname('/cjs/a/b/')),
  ],
  descriptors: {
    basenameLength: path.basename.length,
    dirnameLength: path.dirname.length,
    basenameName: path.basename.name,
    dirnameName: path.dirname.name,
    basenameDescriptor: (() => {
      const d = Object.getOwnPropertyDescriptor(path, 'basename');
      return { writable: d.writable, enumerable: d.enumerable, configurable: d.configurable };
    })(),
    dirnameDescriptor: (() => {
      const d = Object.getOwnPropertyDescriptor(path, 'dirname');
      return { writable: d.writable, enumerable: d.enumerable, configurable: d.configurable };
    })(),
  },
};

process.stdout.write(JSON.stringify({ results, extras }) + '\n');
