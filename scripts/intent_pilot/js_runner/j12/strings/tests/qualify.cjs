'use strict';

const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const v8 = require('v8');
const {
  loadAddon,
  makePrivateDir,
  writeBacking,
  stockFromUnits,
  codeUnitsEqual,
  parseStats,
  writeJsonIfRequested,
  forceGc,
} = require('./common.cjs');

const addon = loadAddon();
const results = {
  suite: 'qualify',
  ok: false,
  checks: 0,
  categories: [],
  cases: [],
  node: process.versions.node,
  napi: process.versions.napi,
  capabilities: JSON.parse(addon.capabilities()),
  global_after_lifetime: null,
};
let currentCategory = 'setup';

function check(condition, label) {
  results.checks += 1;
  if (!condition) {
    throw new Error(`qualification failure [${currentCategory}]: ${label}`);
  }
}

function unitsOfString(text) {
  const units = new Array(text.length);
  for (let i = 0; i < text.length; i += 1) units[i] = text.charCodeAt(i);
  return units;
}

function expectThrow(fn, label) {
  let threw = false;
  let caught = null;
  try {
    fn();
  } catch (error) {
    threw = true;
    caught = error;
  }
  check(threw, `${label} should throw`);
  check(caught instanceof Error, `${label} should throw an Error`);
  check(typeof caught.message === 'string' && caught.message.length > 0, `${label} message`);
  return caught;
}

function capture(fn) {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return {
      ok: false,
      name: error && error.name,
      message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
      isError: error instanceof Error,
    };
  }
}

function sameCapture(a, b, label, compareValues = (left, right) => left === right) {
  check(a.ok === b.ok, `${label} ok`);
  if (!a.ok) {
    check(a.name === b.name, `${label} error name`);
    check(a.message === b.message, `${label} error message`);
    check(a.isError === b.isError, `${label} error type`);
  } else {
    check(compareValues(a.value, b.value), `${label} value`);
  }
}

function* matchSnapshots(text, regexFactory) {
  for (const match of text.matchAll(regexFactory())) {
    yield {
      index: match.index,
      length: match.length,
      groups: Array.from(match, (part) => (part === undefined ? null : part)),
    };
  }
}

function sameMatches(leftText, rightText, regexFactory, label) {
  const left = Array.from(matchSnapshots(leftText, regexFactory));
  const right = Array.from(matchSnapshots(rightText, regexFactory));
  check(JSON.stringify(left) === JSON.stringify(right), label);
}

function buildCases() {
  const line = (from, to) => {
    const units = [];
    for (let i = from; i <= to; i += 1) units.push(i);
    return units;
  };
  const cases = [
    { name: 'ascii', units: unitsOfString('Hello, world!\n\t\\"\' @#%^&*()[]{}') },
    { name: 'empty_range_not_used', units: unitsOfString('x') },
    {
      name: 'mixed_utf16',
      units: [
        0x0000, 0x0001, 0x000a, 0x000d, 0x001f, 0x0020, 0x007f, 0x00e9,
        0x00ff, 0x0100, 0x2028, 0x2029, 0x4e2d, 0xac00, 0xfeff, 0xfffe, 0xffff,
        0xd83d, 0xde00, 0x0041,
      ],
    },
    { name: 'lone_high', units: [0x0041, 0xd800, 0x0042, 0xd800, 0x0000, 0xd801] },
    { name: 'lone_low', units: [0xdc00, 0x0041, 0xdfff, 0x0042, 0xdc01] },
    { name: 'reversed_pair', units: [0xde00, 0xd83d, 0xdc00, 0xd800, 0x0041] },
    { name: 'combining_rtl', units: unitsOfString('e\u0301\u0308 \u05d0\u05d1\u05d2 \ud83d\ude00\u200d\ud83d\udc68\u200d\ud83d\udc69') },
    { name: 'json_valid', units: unitsOfString('{"a":1,"b":[true,null,"x"],"c":"\\u0000\\\\\\""}') },
    { name: 'json_bad', units: unitsOfString('{"unterminated":') },
    { name: 'uri_space', units: unitsOfString('a b/c?d=e&f') },
    { name: 'uri_bad_percent', units: unitsOfString('%E0%A4%A') },
    { name: 'uri_lone_surrogate', units: [0x61, 0xd800, 0x62] },
    { name: 'text_with_lines', units: unitsOfString('line one\nline two\r\nline three\n') },
    { name: 'line', units: line(0, 255) },
    {
      name: 'large_page_boundary',
      units: (() => {
        const total = 262145; // 524,290 bytes: not a page multiple
        const units = new Array(total);
        for (let i = 0; i < total; i += 1) {
          if (i % 4093 === 0) units[i] = 0xd800;
          else if (i % 8191 === 0) units[i] = 0xdc00;
          else units[i] = 0x4e00 + ((i * 37 + 11) % 256);
        }
        return units;
      })(),
    },
  ];
  return cases.filter((entry) => entry.name !== 'empty_range_not_used');
}

const cases = buildCases();
const allUnits = [];
const ranges = new Map();
for (const entry of cases) {
  ranges.set(entry.name, { offset: allUnits.length, units: entry.units });
  for (const unit of entry.units) allUnits.push(unit);
}

async function waitFor(predicate, description) {
  for (let pass = 0; pass < 40; pass += 1) {
    await forceGc(2);
    if (predicate()) return;
  }
  check(predicate(), description);
}

function sampleOffsets(length) {
  if (length <= 6000) {
    const offsets = [];
    for (let i = 0; i <= length; i += 1) offsets.push(i);
    return offsets;
  }
  const offsets = new Set([0, 1, 2, 3, 4, 4095, 4096, 4097, 8191, 8192, 16384, length - 1, length - 2, length - 3, length]);
  for (let i = 0; i < 128; i += 1) offsets.add(Math.floor((length * i) / 127));
  for (let base = 2048; base < length; base += 8192) {
    offsets.add(base);
    offsets.add(base + 1);
  }
  return Array.from(offsets).filter((offset) => offset >= 0 && offset <= length).sort((a, b) => a - b);
}

function comparePrimitiveCase(name, ext, stock, units) {
  check(typeof ext === 'string', `${name} typeof string`);
  check(Object.prototype.toString.call(ext) === '[object String]', `${name} string tag`);
  check(ext === stock, `${name} strict equality`);
  check(Object.is(ext, stock), `${name} Object.is`);
  check(ext == stock, `${name} loose equality`);
  check(String(ext) === stock, `${name} String()`);
  check(ext.valueOf() === stock, `${name} valueOf`);
  check(ext.toString() === stock, `${name} toString`);
  check(new String(ext).valueOf() === stock, `${name} boxed valueOf`);
  check(ext.length === stock.length && ext.length === units.length, `${name} length`);

  const codeCount = units.length <= 6000 ? units.length : 512;
  for (let i = 0; i < codeCount; i += 1) {
    const index = units.length <= 6000 ? i : Math.floor((units.length - 1) * i / (codeCount - 1));
    check(ext.charCodeAt(index) === units[index], `${name} charCodeAt ${index}`);
    check(ext.codePointAt(index) === stock.codePointAt(index), `${name} codePointAt ${index}`);
    check(ext.at(index) === stock.at(index), `${name} at ${index}`);
    check(ext.at(index - units.length) === stock.at(index - units.length), `${name} negative at ${index}`);
  }
  check(Number.isNaN(ext.charCodeAt(units.length)), `${name} charCodeAt out of range`);
  check(ext.codePointAt(units.length) === undefined, `${name} codePointAt out of range`);
  check(ext.at(units.length) === undefined, `${name} at out of range`);

  for (const offset of sampleOffsets(units.length)) {
    check(ext.charAt(offset) === stock.charAt(offset), `${name} charAt ${offset}`);
    check(ext.slice(offset) === stock.slice(offset), `${name} slice ${offset}`);
    check(ext.slice(offset, offset + 7) === stock.slice(offset, offset + 7), `${name} slice window ${offset}`);
    check(ext.substring(offset, offset + 7) === stock.substring(offset, offset + 7), `${name} substring ${offset}`);
    check(ext.substr(offset, 7) === stock.substr(offset, 7), `${name} substr ${offset}`);
  }
  for (const offset of [0, 1, 2, 5, units.length]) {
    for (const end of [0, 1, 3, units.length, units.length + 3]) {
      check(ext.slice(offset, end) === stock.slice(offset, end), `${name} slice ${offset},${end}`);
      check(ext.substring(offset, end) === stock.substring(offset, end), `${name} substring ${offset},${end}`);
      check(ext.slice(-offset, -end) === stock.slice(-offset, -end), `${name} negative slice ${offset},${end}`);
    }
  }

  check(ext + '!' === stock + '!', `${name} concat rhs`);
  check('!' + ext === '!' + stock, `${name} concat lhs`);
  check(`${ext}` === `${stock}`, `${name} template literal`);
  check(ext.concat('x', 'y') === stock.concat('x', 'y'), `${name} concat`);
  if (units.length <= 256) {
    check(ext.repeat(3) === stock.repeat(3), `${name} repeat`);
    check(ext.padStart(units.length + 4, '.') === stock.padStart(units.length + 4, '.'), `${name} padStart`);
    check(ext.padEnd(units.length + 4, '.') === stock.padEnd(units.length + 4, '.'), `${name} padEnd`);
    check(JSON.stringify(ext.split('')) === JSON.stringify(stock.split('')), `${name} split empty`);
    check(JSON.stringify(ext.split(/(.{1,3})/)) === JSON.stringify(stock.split(/(.{1,3})/)), `${name} split regex`);
    check(JSON.stringify(Array.from(ext)) === JSON.stringify(Array.from(stock)), `${name} iterator`);
    check(JSON.stringify([...ext]) === JSON.stringify([...stock]), `${name} spread`);
    check(JSON.stringify(Array.from(ext).map((char) => char.charCodeAt(0))) ===
      JSON.stringify(Array.from(stock).map((char) => char.charCodeAt(0))), `${name} code points`);
  }

  const needleStart = Math.min(3, Math.max(0, units.length - 2));
  const needle = stock.slice(needleStart, needleStart + 2);
  check(ext.indexOf(needle) === stock.indexOf(needle), `${name} indexOf`);
  check(ext.lastIndexOf(needle) === stock.lastIndexOf(needle), `${name} lastIndexOf`);
  check(ext.includes(needle) === stock.includes(needle), `${name} includes`);
  check(ext.startsWith(needle) === stock.startsWith(needle), `${name} startsWith`);
  check(ext.endsWith(needle) === stock.endsWith(needle), `${name} endsWith`);
  check(ext.search(/line|A|中|./u) === stock.search(/line|A|中|./u), `${name} search`);
  check(ext.replace(/[aA]/, 'Z') === stock.replace(/[aA]/, 'Z'), `${name} replace`);
  check(ext.replaceAll('line', 'LINE') === stock.replaceAll('line', 'LINE'), `${name} replaceAll`);
  check(ext.trim() === stock.trim(), `${name} trim`);
  check(ext.trimStart() === stock.trimStart(), `${name} trimStart`);
  check(ext.trimEnd() === stock.trimEnd(), `${name} trimEnd`);
  check(ext.toUpperCase() === stock.toUpperCase(), `${name} toUpperCase`);
  check(ext.toLowerCase() === stock.toLowerCase(), `${name} toLowerCase`);
  check(ext.toLocaleUpperCase('en') === stock.toLocaleUpperCase('en'), `${name} toLocaleUpperCase`);
  check(ext.toLocaleLowerCase('tr') === stock.toLocaleLowerCase('tr'), `${name} toLocaleLowerCase`);
  check(ext.normalize() === stock.normalize(), `${name} normalize NFC`);
  check(ext.normalize('NFD') === stock.normalize('NFD'), `${name} normalize NFD`);
  check(ext.normalize('NFKC') === stock.normalize('NFKC'), `${name} normalize NFKC`);
  check(ext.normalize('NFKD') === stock.normalize('NFKD'), `${name} normalize NFKD`);
  if (typeof ext.isWellFormed === 'function') {
    check(ext.isWellFormed() === stock.isWellFormed(), `${name} isWellFormed`);
    check(ext.toWellFormed() === stock.toWellFormed(), `${name} toWellFormed`);
  }
  check(Intl.Collator('en').compare(ext, stock) === 0, `${name} collator`);
  check(ext.localeCompare(stock) === 0, `${name} localeCompare`);

  check(ext < stock === false && stock < ext === false, `${name} ordering`);
  check(ext <= stock && ext >= stock, `${name} ordering inclusive`);
  check(JSON.stringify(['b', stock, 'a'].sort()) === JSON.stringify(['b', ext, 'a'].sort()), `${name} sort`);

  sameMatches(ext, stock, () => /./gu, `${name} regex dotAll`);
  sameMatches(ext, stock, () => /\p{L}+/gu, `${name} regex property`);
  sameMatches(ext, stock, () => /(.)\1/gu, `${name} regex backref`);
  sameMatches(ext, stock, () => /^.*$/gsu, `${name} regex line`);

  const map = new Map([[stock, 'stock']]);
  check(map.get(ext) === 'stock', `${name} Map lookup`);
  map.set(ext, 'external');
  check(map.size === 1, `${name} Map equality key`);
  const set = new Set([stock, ext, stock]);
  check(set.size === 1 && set.has(ext), `${name} Set equality`);
  const dictionary = { [stock]: 7 };
  check(dictionary[ext] === 7, `${name} object property lookup`);
  check(Object.hasOwn(dictionary, ext), `${name} hasOwn property`);
  check(ext in dictionary, `${name} in operator`);
  check(Object.keys(dictionary)[0] === stock, `${name} Object.keys key`);
  check(Object.getOwnPropertyDescriptor(dictionary, ext).value === 7, `${name} descriptor`);

  check(JSON.stringify(ext) === JSON.stringify(stock), `${name} JSON.stringify`);
  check(JSON.stringify({ key: ext, nested: [ext] }) === JSON.stringify({ key: stock, nested: [stock] }), `${name} JSON nested`);
  const parsed = JSON.parse(JSON.stringify(ext));
  check(codeUnitsEqual(parsed, stock), `${name} JSON roundtrip`);
  if (name !== 'large_page_boundary') {
    const jsonRoundtripStock = JSON.parse(JSON.stringify(stock));
    check(codeUnitsEqual(parsed, jsonRoundtripStock), `${name} JSON roundtrip stock`);
  }

  const utf16 = Buffer.from(ext, 'utf16le');
  check(utf16.equals(Buffer.from(stock, 'utf16le')), `${name} Buffer utf16le`);
  check(Buffer.from(ext, 'utf8').equals(Buffer.from(stock, 'utf8')), `${name} Buffer utf8`);
  check(Buffer.from(ext, 'latin1').equals(Buffer.from(stock, 'latin1')), `${name} Buffer latin1`);
  check(Buffer.from(new TextEncoder().encode(ext)).equals(Buffer.from(new TextEncoder().encode(stock))), `${name} TextEncoder`);
  check(new TextDecoder('utf-16le').decode(utf16) === new TextDecoder('utf-16le').decode(Buffer.from(stock, 'utf16le')), `${name} TextDecoder`);

  const hashUtf16 = crypto.createHash('sha256').update(ext, 'utf16le').digest('hex');
  const stockHashUtf16 = crypto.createHash('sha256').update(stock, 'utf16le').digest('hex');
  check(hashUtf16 === stockHashUtf16, `${name} sha256 utf16le`);
  const hashUtf8 = crypto.createHash('sha256').update(ext).digest('hex');
  check(hashUtf8 === crypto.createHash('sha256').update(stock).digest('hex'), `${name} sha256 default`);

  const serialized = v8.serialize(ext);
  check(serialized.equals(v8.serialize(stock)), `${name} v8.serialize bytes`);
  check(v8.deserialize(serialized) === stock, `${name} v8.deserialize`);
  if (typeof structuredClone === 'function') {
    check(structuredClone(ext) === stock, `${name} structuredClone`);
    check(structuredClone({ s: ext }).s === stock, `${name} structuredClone object`);
  }

  let caught;
  try {
    throw ext;
  } catch (error) {
    caught = error;
  }
  check(caught === ext && caught === stock, `${name} throw/catch identity`);
  const errorWithMessage = new Error(ext);
  check(errorWithMessage.message === stock, `${name} Error message`);
  check(errorWithMessage.name === 'Error', `${name} Error name`);
  check(String(errorWithMessage) === `Error: ${stock}`, `${name} Error string`);

  sameCapture(
    capture(() => JSON.parse(ext)),
    capture(() => JSON.parse(stock)),
    `${name} JSON.parse capture`,
    (left, right) => JSON.stringify(left) === JSON.stringify(right),
  );
  sameCapture(capture(() => encodeURIComponent(ext)), capture(() => encodeURIComponent(stock)), `${name} encodeURIComponent`);
  sameCapture(capture(() => decodeURIComponent(ext)), capture(() => decodeURIComponent(stock)), `${name} decodeURIComponent`);
  sameCapture(capture(() => ext.normalize('NOT_A_FORM')), capture(() => stock.normalize('NOT_A_FORM')), `${name} normalize exception`);
  sameCapture(capture(() => String.prototype.startsWith.call(ext, needle)), capture(() => String.prototype.startsWith.call(stock, needle)), `${name} generic method`);
  sameCapture(capture(() => ext.match(new RegExp('('))), capture(() => stock.match(new RegExp('('))), `${name} regexp cache`);
}

async function main() {
  const dir = makePrivateDir();
  let exitCode = 0;
  try {
    const backing = path.join(dir, 'qualify.bin');
    const backingBytes = writeBacking(backing, allUnits, 0o400);
    const inputDigestBefore = crypto.createHash('sha256').update(fs.readFileSync(backing)).digest('hex');
    const inputModeBefore = fs.statSync(backing).mode & 0o7777;
    const totalBackingsBefore = parseStats(addon.global_stats()).total_backings;
    const handle = addon.open(backing);
    const openStats = parseStats(addon.stats(handle));
    check(openStats.bytes === backingBytes, 'backing bytes');
    check(openStats.units === allUnits.length, 'backing units');
    check(openStats.sealed === true && openStats.seals === 15, 'memfd kernel seals applied');
    check(openStats.sealed_copy_bytes === backingBytes, 'sealed copy bytes charged');
    check(openStats.strings === 0 && openStats.external === 0 && openStats.live === 0, 'initial stats');
    check(
      crypto.createHash('sha256').update(fs.readFileSync(backing)).digest('hex') === inputDigestBefore &&
        (fs.statSync(backing).mode & 0o7777) === inputModeBefore &&
        fs.statSync(backing).size === backingBytes,
      'input fixture unchanged by open',
    );

    currentCategory = 'no-writable-mapping';
    const mapsText = fs.readFileSync('/proc/self/maps', 'utf8');
    const inputMapLines = mapsText.split('\n').filter((line) => line.includes(backing));
    check(inputMapLines.length === 0, 'input fixture is never mapped');
    const memfdMapLines = mapsText
      .split('\n')
      .filter((line) => line.includes('memfd:ozma-j12-strings'));
    check(memfdMapLines.length >= 1, 'sealed memfd has a process mapping');
    for (const line of memfdMapLines) {
      const fields = line.trim().split(/\s+/);
      const permissions = fields[1];
      check(permissions[0] === 'r', 'sealed memfd mapping readable');
      check(permissions[1] === '-' && permissions[2] === '-', 'sealed memfd mapping has no write/exec permission');
      check(permissions[3] === 's', 'sealed memfd mapping is shared read-only');
      check(!permissions.includes('w'), 'sealed memfd mapping is not writable');
    }
    results.categories.push('no-writable-mapping');

    currentCategory = 'primitive-equivalence';
    for (const entry of cases) {
      const range = ranges.get(entry.name);
      const ext = addon.external(handle, range.offset, range.units.length);
      const stock = stockFromUnits(entry.units);
      comparePrimitiveCase(entry.name, ext, stock, entry.units);
      results.cases.push(entry.name);
    }
    results.categories.push('primitive-equivalence');

    currentCategory = 'stats-invariants';
    const afterCases = parseStats(addon.stats(handle));
    check(afterCases.copied === 0, 'Node copied flag remained false');
    check(afterCases.external === afterCases.strings, 'all attempts external');
    check(afterCases.live === afterCases.external - afterCases.finalized, 'live arithmetic');
    check(afterCases.finalized > 0, 'some finalizers ran during cases');
    check(afterCases.finalized <= afterCases.external, 'finalized bound');
    results.categories.push('stats-invariants');

    currentCategory = 'range-and-handle-validation';
    const bytesBeforeErrors = parseStats(addon.global_stats());
    expectThrow(() => addon.external(), 'external no args');
    expectThrow(() => addon.external(handle), 'external one arg');
    expectThrow(() => addon.external(handle, 0), 'external two args');
    expectThrow(() => addon.external('1', 0, 1), 'external string handle');
    expectThrow(() => addon.external(handle, '0', 1), 'external string offset');
    expectThrow(() => addon.external(handle, 0, '1'), 'external string length');
    expectThrow(() => addon.external(0, 0, 1), 'external zero handle');
    expectThrow(() => addon.external(-1, 0, 1), 'external negative handle');
    expectThrow(() => addon.external(1.5, 0, 1), 'external fractional handle');
    expectThrow(() => addon.external(999999, 0, 1), 'external unknown handle');
    expectThrow(() => addon.external(handle, -1, 1), 'external negative offset');
    expectThrow(() => addon.external(handle, 1.5, 1), 'external fractional offset');
    expectThrow(() => addon.external(handle, NaN, 1), 'external NaN offset');
    expectThrow(() => addon.external(handle, Infinity, 1), 'external Infinity offset');
    expectThrow(() => addon.external(handle, Number.MAX_SAFE_INTEGER, 1), 'external huge offset');
    expectThrow(() => addon.external(handle, 0, 0), 'external zero length');
    expectThrow(() => addon.external(handle, 0, -1), 'external negative length');
    expectThrow(() => addon.external(handle, 0, 1.5), 'external fractional length');
    expectThrow(() => addon.external(handle, 0, NaN), 'external NaN length');
    expectThrow(() => addon.external(handle, 0, Number.MAX_SAFE_INTEGER), 'external huge length');
    expectThrow(() => addon.external(handle, 0, 32 * 1024 * 1024 + 1), 'external over range limit');
    expectThrow(() => addon.external(handle, allUnits.length, 1), 'external offset at end');
    expectThrow(() => addon.external(handle, allUnits.length - 1, 2), 'external range past end');
    expectThrow(() => addon.external(handle, Math.floor(allUnits.length / 2), allUnits.length), 'external length past end');
    expectThrow(() => addon.stats(0), 'stats zero handle');
    expectThrow(() => addon.stats(999999), 'stats unknown handle');
    expectThrow(() => addon.open(), 'open no arg');
    expectThrow(() => addon.open(7), 'open numeric arg');
    const bytesAfterErrors = parseStats(addon.global_stats());
    check(bytesAfterErrors.total_backings === bytesBeforeErrors.total_backings, 'failed calls did not map backings');
    results.categories.push('range-and-handle-validation');

    currentCategory = 'invalid-backing-files';
    const invalidBackingsBefore = parseStats(addon.global_stats()).total_backings;
    const validSource = path.join(dir, 'valid-source.bin');
    writeBacking(validSource, unitsOfString('private synthetic source'), 0o400);
    const writable = path.join(dir, 'writable.bin');
    writeBacking(writable, unitsOfString('writable'), 0o600);
    expectThrow(() => addon.open(writable), 'open mode 0600');
    const groupReadable = path.join(dir, 'group-readable.bin');
    writeBacking(groupReadable, unitsOfString('group readable'), 0o440);
    expectThrow(() => addon.open(groupReadable), 'open mode 0440');
    const worldReadable = path.join(dir, 'world-readable.bin');
    writeBacking(worldReadable, unitsOfString('world readable'), 0o404);
    expectThrow(() => addon.open(worldReadable), 'open mode 0404');
    const odd = path.join(dir, 'odd.bin');
    fs.writeFileSync(odd, Buffer.from([1, 2, 3]), { mode: 0o400 });
    fs.chmodSync(odd, 0o400);
    expectThrow(() => addon.open(odd), 'open odd size');
    const empty = path.join(dir, 'empty.bin');
    fs.writeFileSync(empty, Buffer.alloc(0), { mode: 0o400 });
    fs.chmodSync(empty, 0o400);
    expectThrow(() => addon.open(empty), 'open empty file');
    expectThrow(() => addon.open(dir), 'open directory');
    const symlink = path.join(dir, 'symlink.bin');
    fs.symlinkSync(validSource, symlink);
    expectThrow(() => addon.open(symlink), 'open symlink');
    const linkedSource = path.join(dir, 'linked-source.bin');
    writeBacking(linkedSource, unitsOfString('linked source'), 0o400);
    const hardlink = path.join(dir, 'hardlink.bin');
    fs.linkSync(linkedSource, hardlink);
    expectThrow(() => addon.open(linkedSource), 'open hardlink source');
    expectThrow(() => addon.open(hardlink), 'open hardlink alias');
    const oversize = path.join(dir, 'oversize.bin');
    fs.writeFileSync(oversize, Buffer.alloc(0), { mode: 0o600 });
    fs.truncateSync(oversize, 256 * 1024 * 1024 + 2);
    fs.chmodSync(oversize, 0o400);
    expectThrow(() => addon.open(oversize), 'open oversize sparse file');
    expectThrow(() => addon.open(path.join(dir, 'missing.bin')), 'open missing file');
    expectThrow(() => addon.open(`${backing}\u0000suffix`), 'open NUL-suffixed path');
    check(parseStats(addon.global_stats()).total_backings === invalidBackingsBefore, 'invalid opens did not map');
    results.categories.push('invalid-backing-files');

    currentCategory = 'lifetime-and-finalization';
    const lifetimeUnits = new Array(70001);
    for (let i = 0; i < lifetimeUnits.length; i += 1) lifetimeUnits[i] = 0x4e00 + (i % 300);
    const lifetimeFile = path.join(dir, 'lifetime.bin');
    const lifetimeBytes = writeBacking(lifetimeFile, lifetimeUnits, 0o400);
    const baseline = parseStats(addon.global_stats());
    const hLifetime = addon.open(lifetimeFile);
    let externalSeen = '';
    (() => {
      const live = addon.external(hLifetime, 0, lifetimeUnits.length);
      externalSeen = `${live.length}:${live.charCodeAt(0)}:${live.charCodeAt(lifetimeUnits.length - 1)}`;
    })();
    check(externalSeen === `${lifetimeUnits.length}:${lifetimeUnits[0]}:${lifetimeUnits[lifetimeUnits.length - 1]}`, 'lifetime string content');
    const statsBeforeClose = parseStats(addon.stats(hLifetime));
    check(statsBeforeClose.live >= 1, 'lifetime live count');
    addon.close(hLifetime);
    const afterClose = parseStats(addon.global_stats());
    check(afterClose.live_backings >= baseline.live_backings + 1, 'mapping alive after handle close');
    check(afterClose.mapped_bytes >= baseline.mapped_bytes + lifetimeBytes, 'mapped bytes alive after handle close');
    expectThrow(() => addon.stats(hLifetime), 'closed handle stats');
    expectThrow(() => addon.external(hLifetime, 0, 1), 'closed handle external');
    expectThrow(() => addon.close(hLifetime), 'double close');
    await waitFor(
      () => parseStats(addon.global_stats()).live_backings === baseline.live_backings,
      'mapping unmapped after last user finalized',
    );
    const afterFinalize = parseStats(addon.global_stats());
    check(afterFinalize.mapped_bytes === baseline.mapped_bytes, 'mapped bytes restored');
    check(afterFinalize.unmapped_backings >= baseline.unmapped_backings + 1, 'unmapped counter incremented');
    check(afterFinalize.finalized >= baseline.finalized + 1, 'external finalizer ran');

    const unlinkFile = path.join(dir, 'unlink.bin');
    writeBacking(unlinkFile, lifetimeUnits.slice(0, 20000), 0o400);
    const hUnlink = addon.open(unlinkFile);
    let unlinkValue;
    (() => {
      const first = addon.external(hUnlink, 0, 20000);
      fs.unlinkSync(unlinkFile);
      addon.close(hUnlink);
      // Keep the live primitive reachable across unlink and close.
      unlinkValue = first.slice(1000, 1008);
      check(first.length === 20000 && first.charCodeAt(19999) === lifetimeUnits[19999], 'unlinked mapping content');
    })();
    check(unlinkValue.length === 8, 'unlinked slice length');
    await waitFor(
      () => parseStats(addon.global_stats()).live_backings === baseline.live_backings,
      'unlinked mapping unmapped after finalization',
    );
    // Mutate and truncate the original fixture after open while strings are live.
    const mutateFile = path.join(dir, 'mutate.bin');
    const mutateUnits = new Array(5001);
    for (let i = 0; i < mutateUnits.length; i += 1) mutateUnits[i] = 0x4e00 + ((i * 13) % 300);
    writeBacking(mutateFile, mutateUnits, 0o400);
    const mutateStock = stockFromUnits(mutateUnits);
    const mutateExpectedHash = crypto.createHash('sha256').update(mutateStock, 'utf16le').digest('hex');
    (() => {
      const hMutate = addon.open(mutateFile);
      const live = addon.external(hMutate, 0, mutateUnits.length);
      check(
        crypto.createHash('sha256').update(live, 'utf16le').digest('hex') === mutateExpectedHash,
        'fixture content before mutation',
      );
      fs.chmodSync(mutateFile, 0o600);
      const replacement = Buffer.alloc(512, 0x5a);
      replacement.writeUInt16LE(0x0041, 0);
      fs.writeFileSync(mutateFile, replacement);
      check(fs.statSync(mutateFile).size === 512, 'fixture overwritten after open');
      fs.truncateSync(mutateFile, 0);
      check(fs.statSync(mutateFile).size === 0, 'fixture truncated after open');
      check(live.length === mutateUnits.length, 'live string length after source mutation');
      check(
        crypto.createHash('sha256').update(live, 'utf16le').digest('hex') === mutateExpectedHash,
        'live string hash unchanged after source overwrite/truncate',
      );
      const liveSlice = live.slice(100, 356);
      check(liveSlice === mutateStock.slice(100, 356), 'live slice unchanged after source mutation');
      const liveSecond = addon.external(hMutate, 500, mutateUnits.length - 500);
      check(
        crypto.createHash('sha256').update(liveSecond, 'utf16le').digest('hex') ===
          crypto.createHash('sha256').update(mutateStock.slice(500), 'utf16le').digest('hex'),
        'new range after source mutation still original',
      );
      check(parseStats(addon.stats(hMutate)).sealed === true, 'mutated-source backing still sealed');
      addon.close(hMutate);
      check(live.charCodeAt(1) === mutateUnits[1], 'string survives handle close after mutation');
    })();
    await waitFor(
      () => parseStats(addon.global_stats()).live_backings === baseline.live_backings,
      'mutated-source backing unmapped after finalization',
    );
    results.global_after_lifetime = parseStats(addon.global_stats());
    results.categories.push('lifetime-and-finalization');

    // Close the original qualification handle and let remaining references go.
    addon.close(handle);
    check(
      crypto.createHash('sha256').update(fs.readFileSync(backing)).digest('hex') === inputDigestBefore &&
        (fs.statSync(backing).mode & 0o7777) === inputModeBefore &&
        fs.statSync(backing).size === backingBytes,
      'main qualification fixture unchanged at end',
    );
    results.global_after_lifetime = parseStats(addon.global_stats());
    results.ok = true;
    process.stdout.write(`qualify ok: ${results.checks} checks across ${results.cases.length} cases\n`);
  } catch (error) {
    results.error = {
      category: currentCategory,
      name: error && error.name,
      message: error && error.message,
    };
    process.stderr.write(`qualify FAILED: ${currentCategory}: ${error && error.stack ? error.stack : error}\n`);
    exitCode = 1;
  } finally {
    try {
      fs.rmSync(dir, { recursive: true, force: true });
    } catch (_) {
      // Best-effort cleanup of the private synthetic directory.
    }
  }
  writeJsonIfRequested(process.argv, results);
  process.exitCode = exitCode;
}

main();
