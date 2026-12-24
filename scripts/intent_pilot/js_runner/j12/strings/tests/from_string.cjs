'use strict';

const crypto = require('crypto');
const {
  loadAddon,
  parseStats,
  codeUnitsEqual,
  writeJsonIfRequested,
} = require('./common.cjs');

const addon = loadAddon();
const results = {
  suite: 'from_string',
  ok: false,
  node: process.versions.node,
  napi: process.versions.napi,
  checks: 0,
  categories: [],
  capabilities: JSON.parse(addon.capabilities()),
  initial_stats: null,
  handle_cap: null,
  byte_cap: null,
  final_stats: null,
  error: null,
};
let category = 'setup';

function check(condition, label) {
  results.checks += 1;
  if (!condition) throw new Error(`from_string failure [${category}]: ${label}`);
}

function expectThrow(fn, label, expectedName) {
  let caught = null;
  try {
    fn();
  } catch (error) {
    caught = error;
  }
  check(caught instanceof Error, `${label} should throw`);
  if (expectedName) check(caught.name === expectedName, `${label} name`);
  return caught;
}

function capture(fn) {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return { ok: false, name: error.name, message: error.message };
  }
}

function sameCapture(a, b, label, compareValues = (left, right) => left === right) {
  check(a.ok === b.ok, `${label} ok`);
  if (!a.ok) {
    check(a.name === b.name, `${label} name`);
    check(a.message === b.message, `${label} message`);
  } else {
    check(compareValues(a.value, b.value), `${label} value`);
  }
}

async function forceGcPasses(passes = 8) {
  for (let i = 0; i < passes; i += 1) {
    global.gc();
    await new Promise((resolve) => setImmediate(resolve));
  }
}

async function waitFor(predicate, label) {
  for (let pass = 0; pass < 60; pass += 1) {
    await forceGcPasses(2);
    if (predicate()) return;
  }
  check(predicate(), label);
}

function readMemfdMaps() {
  return require('fs')
    .readFileSync('/proc/self/maps', 'utf8')
    .split('\n')
    .filter((line) => line.includes('memfd:ozma-j12-strings'));
}

function assertMemfdReadOnlyRows(label) {
  const rows = readMemfdMaps();
  for (const row of rows) {
    const fields = row.trim().split(/\s+/);
    const perms = fields[1];
    check(perms === 'r--s', `${label} memfd mapping r--s`);
  }
  return rows.length;
}

async function main() {
  const initial = parseStats(addon.global_stats());
  results.initial_stats = initial;
  check(results.capabilities.sealed_memfd === true, 'capabilities sealed_memfd');
  check(results.capabilities.required_seals === 15, 'capabilities required seals');
  check(results.capabilities.max_live_backings === 64, 'capabilities live backing cap');
  check(results.capabilities.max_live_sealed_bytes === 96 * 1024 * 1024, 'capabilities live byte cap');

  category = 'argument-contract';
  check(typeof addon.fromString === 'function', 'fromString exported');
  let trapCalled = false;
  const trappingObject = {
    toString() {
      trapCalled = true;
      return 'trapped';
    },
    valueOf() {
      trapCalled = true;
      return 'trapped';
    },
  };
  for (const [label, value] of [
    ['number', 7],
    ['boolean', true],
    ['null', null],
    ['undefined', undefined],
    ['bigint', 7n],
    ['symbol', Symbol('s')],
    ['object', trappingObject],
    ['array', ['x']],
  ]) {
    expectThrow(() => addon.fromString(value), `reject ${label}`, 'TypeError');
  }
  check(trapCalled === false, 'non-string objects are not coerced or intercepted');
  expectThrow(() => addon.fromString(), 'reject missing argument', 'TypeError');
  category = 'empty-string';
  const beforeEmpty = parseStats(addon.global_stats());
  const empty = addon.fromString('');
  check(empty === '' && typeof empty === 'string', 'empty string returned unchanged');
  const afterEmpty = parseStats(addon.global_stats());
  check(afterEmpty.from_string_calls === beforeEmpty.from_string_calls + 1, 'empty counted as call');
  check(afterEmpty.from_string_empty === beforeEmpty.from_string_empty + 1, 'empty counted as empty');
  check(afterEmpty.from_string_external === beforeEmpty.from_string_external, 'empty allocated no backing');
  check(afterEmpty.live_backings === beforeEmpty.live_backings, 'empty live backing unchanged');

  category = 'primitive-equivalence-and-sealed';
  const cases = [
    ['ascii', 'Hello, sealed UTF-16!\n\t\\"\' @#%^&*()[]{}'],
    ['nul', String.fromCharCode(0x0000, 0x0041, 0x0000, 0x4e2d)],
    ['lone_high', String.fromCharCode(0x0041, 0xd800, 0x0042, 0xd800)],
    ['lone_low', String.fromCharCode(0xdc00, 0x0041, 0xdfff, 0x0042)],
    ['reversed_pair', String.fromCharCode(0xde00, 0xd83d, 0x0041)],
    ['mixed', String.fromCharCode(0x007f, 0x00e9, 0x4e2d, 0xac00, 0xfeff, 0xffff, 0xd83d, 0xde00)],
    ['json', '{"a":1,"b":[true,null,"x"],"c":"\\u0000"}'],
    ['bad_json', '{"unterminated":'],
    ['uri_lone', String.fromCharCode(0x61, 0xd800, 0x62)],
    ['text_lines', 'line one\nline two\r\nline three\n'],
    ['large', String.fromCharCode(...Array.from({ length: 4096 }, (_, i) => 0x4e00 + (i % 300)))],
  ];
  for (const [name, stock] of cases) {
    const before = parseStats(addon.global_stats());
    let ext = addon.fromString(stock);
    const bytes = stock.length * 2;
    check(typeof ext === 'string', `${name} primitive type`);
    check(ext === stock && Object.is(ext, stock), `${name} equality`);
    check(ext.length === stock.length, `${name} length`);
    for (let i = 0; i < stock.length; i += 1) {
      check(ext.charCodeAt(i) === stock.charCodeAt(i), `${name} code unit ${i}`);
    }
    check(ext.slice(0, 7) === stock.slice(0, 7), `${name} slice`);
    check(ext.slice(-7) === stock.slice(-7), `${name} negative slice`);
    check(
      crypto.createHash('sha256').update(ext, 'utf16le').digest('hex') ===
        crypto.createHash('sha256').update(stock, 'utf16le').digest('hex'),
      `${name} sha256 utf16le`,
    );
    check(JSON.stringify(ext) === JSON.stringify(stock), `${name} JSON.stringify`);
    check(codeUnitsEqual(JSON.parse(JSON.stringify(ext)), stock), `${name} JSON roundtrip`);
    check(
      Buffer.from(ext, 'utf16le').equals(Buffer.from(stock, 'utf16le')),
      `${name} Buffer bytes`,
    );
    sameCapture(
      capture(() => encodeURIComponent(ext)),
      capture(() => encodeURIComponent(stock)),
      `${name} encodeURIComponent`,
    );
    sameCapture(
      capture(() => JSON.parse(ext)),
      capture(() => JSON.parse(stock)),
      `${name} JSON.parse`,
      (left, right) => JSON.stringify(left) === JSON.stringify(right),
    );
    const map = new Map([[stock, 1]]);
    check(map.get(ext) === 1, `${name} Map lookup`);
    const after = parseStats(addon.global_stats());
    check(after.from_string_calls === before.from_string_calls + 1, `${name} call count`);
    check(after.from_string_external === before.from_string_external + 1, `${name} external count`);
    check(after.from_string_fallbacks_capacity === before.from_string_fallbacks_capacity, `${name} no capacity fallback`);
    check(after.from_string_fallbacks_error === before.from_string_fallbacks_error, `${name} no error fallback`);
    check(after.sealed_copy_bytes === before.sealed_copy_bytes + bytes, `${name} copy bytes charged`);
    check(after.from_string_copied_bytes === before.from_string_copied_bytes + bytes, `${name} fromString copy bytes`);
    check(after.live_backings === before.live_backings + 1, `${name} live backing added`);
    check(after.mapped_bytes === before.mapped_bytes + bytes, `${name} mapped bytes added`);
    if (name === 'ascii') {
      const rows = assertMemfdReadOnlyRows('fromString');
      check(rows >= 1, 'fromString sealed memfd mapping present');
    }
    ext = null;
    const afterDrop = parseStats(addon.global_stats());
    check(afterDrop.live_backings >= before.live_backings, `${name} live until GC`);
    await waitFor(
      () => parseStats(addon.global_stats()).live_backings === before.live_backings,
      `${name} backing unmapped after finalization`,
    );
    const afterFinal = parseStats(addon.global_stats());
    check(afterFinal.mapped_bytes === before.mapped_bytes, `${name} mapped bytes restored`);
    check(afterFinal.finalized >= before.finalized + 1, `${name} finalizer ran`);
  }
  results.categories.push('argument-contract', 'empty-string', 'primitive-equivalence-and-sealed');

  // Handle cap: 64 live fromString backings fit; the 65th must return the
  // original JS primitive unchanged and charge a capacity fallback.
  category = 'handle-cap-fallback';
  const beforeCap = parseStats(addon.global_stats());
  function makeHandleCapItems(count) {
    const items = [];
    for (let i = 0; i < count; i += 1) {
      const stock = `handle-cap-${String(i).padStart(3, '0')}-` + String.fromCharCode(0x4e2d);
      const ext = addon.fromString(stock);
      check(ext === stock, `handle cap item ${i} equality`);
      check(ext.length === stock.length, `handle cap item ${i} length`);
      items.push(ext);
    }
    return items;
  }
  let retained = makeHandleCapItems(results.capabilities.max_live_backings);
  const atCap = parseStats(addon.global_stats());
  check(atCap.live_backings === beforeCap.live_backings + results.capabilities.max_live_backings, 'handle cap reached');
  check(atCap.from_string_external === beforeCap.from_string_external + results.capabilities.max_live_backings, 'handle cap external count');
  const fallbackStock = 'handle-cap-overflow-' + String.fromCharCode(0x4e2d, 0xd800);
  let fallbackOriginal = fallbackStock;
  const fallbackValue = addon.fromString(fallbackStock);
  check(fallbackValue === fallbackOriginal, '64+1 fallback returns original primitive');
  check(typeof fallbackValue === 'string' && fallbackValue.length === fallbackStock.length, '64+1 fallback shape');
  const afterFallback = parseStats(addon.global_stats());
  check(afterFallback.from_string_fallbacks_capacity === beforeCap.from_string_fallbacks_capacity + 1, '64+1 capacity fallback counted');
  check(afterFallback.from_string_external === atCap.from_string_external, '64+1 no external backing added');
  check(afterFallback.live_backings === atCap.live_backings, '64+1 live backing count unchanged');
  check(afterFallback.mapped_bytes === atCap.mapped_bytes, '64+1 mapped bytes unchanged');
  results.handle_cap = {
    cap: results.capabilities.max_live_backings,
    live_backings_at_cap: atCap.live_backings,
    fallback_original_equal: fallbackValue === fallbackOriginal,
    fallbacks_capacity_delta: afterFallback.from_string_fallbacks_capacity - beforeCap.from_string_fallbacks_capacity,
  };
  retained = null;
  fallbackOriginal = null;
  await waitFor(
    () => parseStats(addon.global_stats()).live_backings === beforeCap.live_backings,
    'handle-cap backings unmapped after finalization',
  );
  const afterCapRelease = parseStats(addon.global_stats());
  check(afterCapRelease.mapped_bytes === beforeCap.mapped_bytes, 'handle cap mapped bytes released');
  const recoveredStock = 'handle-cap-recovered-' + String.fromCharCode(0x4e2d);
  let recovered = addon.fromString(recoveredStock);
  check(recovered === recoveredStock && recovered.length === recoveredStock.length, 'conversion recovers after cap release');
  const afterRecovered = parseStats(addon.global_stats());
  check(afterRecovered.live_backings === beforeCap.live_backings + 1, 'recovered backing added');
  // Release recovered string in a nested scope/assignment.
  let recoveredRef = recovered;
  recoveredRef = null;
  recovered = null;
  await waitFor(
    () => parseStats(addon.global_stats()).live_backings === beforeCap.live_backings,
    'recovered backing unmapped',
  );
  results.categories.push('handle-cap-fallback');

  // Process-wide live-byte cap: 96 MiB. A 32 Mi code-unit string is 64 MiB.
  // The first copy fits; the second must fail-safe to the original primitive.
  category = 'byte-cap-fallback';
  const bigUnits = 32 * 1024 * 1024;
  const bigBytes = bigUnits * 2;
  let big = String.fromCharCode(0x4e2d).repeat(bigUnits);
  check(big.length === bigUnits, 'big string length');
  const beforeBig = parseStats(addon.global_stats());
  let bigExt = addon.fromString(big);
  check(bigExt === big, 'big conversion equality');
  check(bigExt.length === bigUnits, 'big conversion length');
  check(bigExt.charCodeAt(0) === 0x4e2d && bigExt.charCodeAt(bigUnits - 1) === 0x4e2d, 'big conversion samples');
  const afterBig = parseStats(addon.global_stats());
  check(afterBig.from_string_external === beforeBig.from_string_external + 1, 'big external count');
  check(afterBig.from_string_fallbacks_capacity === beforeBig.from_string_fallbacks_capacity, 'big first fits');
  check(afterBig.live_backings === beforeBig.live_backings + 1, 'big live backing');
  check(afterBig.mapped_bytes === beforeBig.mapped_bytes + bigBytes, 'big sealed bytes charged');
  check(afterBig.sealed_copy_bytes === beforeBig.sealed_copy_bytes + bigBytes, 'big copy bytes charged');
  assertMemfdReadOnlyRows('big');
  let bigOriginal = big;
  let bigFallback = addon.fromString(big);
  check(bigFallback === bigOriginal, 'second big conversion returns original primitive');
  check(bigFallback.length === bigUnits && bigFallback.charCodeAt(12345) === 0x4e2d, 'big fallback content');
  const afterBigFallback = parseStats(addon.global_stats());
  check(
    afterBigFallback.from_string_fallbacks_capacity === beforeBig.from_string_fallbacks_capacity + 1,
    'big byte-cap fallback counted',
  );
  check(afterBigFallback.from_string_external === afterBig.from_string_external, 'big second did not allocate');
  check(afterBigFallback.live_backings === afterBig.live_backings, 'big live backing unchanged');
  check(afterBigFallback.mapped_bytes === afterBig.mapped_bytes, 'big mapped bytes unchanged');
  check(afterBigFallback.sealed_copy_bytes === afterBig.sealed_copy_bytes, 'big second copy not charged');
  results.byte_cap = {
    cap_bytes: results.capabilities.max_live_sealed_bytes,
    string_units: bigUnits,
    string_bytes: bigBytes,
    first_external: true,
    second_fallback_original_equal: bigFallback === bigOriginal,
    mapped_bytes_at_cap: afterBig.mapped_bytes,
    capacity_fallbacks_delta: afterBigFallback.from_string_fallbacks_capacity - beforeBig.from_string_fallbacks_capacity,
  };
  bigExt = null;
  bigFallback = null;
  bigOriginal = null;
  big = null;
  await waitFor(
    () => parseStats(addon.global_stats()).live_backings === beforeBig.live_backings,
    'big sealed backing unmapped after finalization',
  );
  const afterBigRelease = parseStats(addon.global_stats());
  check(afterBigRelease.mapped_bytes === beforeBig.mapped_bytes, 'big mapped bytes released');
  results.categories.push('byte-cap-fallback');

  const finalStats = parseStats(addon.global_stats());
  results.final_stats = finalStats;
  check(finalStats.live_backings === 0, 'final live backings zero');
  check(finalStats.mapped_bytes === 0, 'final mapped bytes zero');
  check(finalStats.live_external === 0, 'final live external zero');
  check(finalStats.copied === 0, 'no engine copied flag');
  check(finalStats.from_string_fallbacks_error === 0, 'no unexpected error fallbacks');
  check(finalStats.from_string_external >= 77, 'external conversions counted');
  check(finalStats.from_string_fallbacks_capacity === 2, 'exactly two capacity fallbacks');
  check(finalStats.from_string_empty === 1, 'one empty string call');
  results.ok = true;
  process.stdout.write(
    `from_string ok: ${results.checks} checks, handle cap ${results.handle_cap.cap}, ` +
      `byte cap ${results.byte_cap.string_bytes} B, final live_backings 0\n`,
  );
}

const fs = require('fs');

(async () => {
  let exitCode = 0;
  try {
    await main();
  } catch (error) {
    exitCode = 1;
    results.error = {
      category,
      name: error && error.name,
      message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
    };
    process.stderr.write(`from_string FAILED: ${category}: ${error && error.stack ? error.stack : error}\n`);
  }
  writeJsonIfRequested(process.argv, results);
  process.exitCode = exitCode;
})();
