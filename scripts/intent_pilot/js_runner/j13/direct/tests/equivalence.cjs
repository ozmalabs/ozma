'use strict';

const crypto = require('crypto');
const v8 = require('v8');
const {
  loadAddon,
  parseStats,
  codeUnitsEqual,
  writeJsonIfRequested,
  forceGc,
  waitForStats,
} = require('./common.cjs');

const addon = loadAddon();
const results = {
  suite: 'equivalence',
  ok: false,
  checks: 0,
  cases: 0,
  categories: [],
  node: process.versions.node,
  napi: process.versions.napi,
  capabilities: JSON.parse(addon.capabilities()),
  final_stats: null,
  error: null,
};
let category = 'setup';

function check(condition, label) {
  results.checks += 1;
  if (!condition) throw new Error(`equivalence failure [${category}]: ${label}`);
}

function stockJoinReply(turn, lines) {
  const parts = new Array(lines);
  for (let j = 0; j < lines; j += 1) {
    parts[j] = `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  const marker = String(turn).padStart(4, '0');
  return `\`\`\`ts\n${parts.join('')}\`\`\`\nENDREPLY${marker}`;
}

function capture(fn) {
  try {
    return { ok: true, value: fn() };
  } catch (error) {
    return { ok: false, name: error.name, message: error.message };
  }
}

function sameCapture(a, b, label) {
  check(a.ok === b.ok, `${label} ok`);
  if (!a.ok) {
    check(a.name === b.name, `${label} name`);
    check(a.message === b.message, `${label} message`);
  } else if (typeof a.value === 'string' || typeof a.value === 'number' || typeof a.value === 'boolean') {
    check(a.value === b.value, `${label} value`);
  } else {
    check(JSON.stringify(a.value) === JSON.stringify(b.value), `${label} value`);
  }
}

async function main() {
  check(results.capabilities.external_string_latin1 === true, 'latin1 external capability');
  check(results.capabilities.synthetic_fixture === 'pty_engine24.synthetic_reply', 'fixture id');
  check(results.capabilities.max_turn === 9999, 'max turn');
  check(results.capabilities.max_lines === 1000, 'max lines');
  check(results.capabilities.max_reply_bytes === 65536, 'max reply bytes');
  check(results.capabilities.max_live_bytes === 40 * 1024 * 1024, 'max live bytes');

  const turns = [0, 1, 7, 9, 10, 12, 42, 99, 100, 649, 999, 1000, 9999];
  const linesList = [0, 1, 2, 3, 10, 1000];
  let heldBytes = 0;
  let heldCount = 0;
  category = 'differential-js';
  for (const turn of turns) {
    for (const lines of linesList) {
      const before = parseStats(addon.stats());
      let ext = addon.reply(turn, lines);
      const stock = stockJoinReply(turn, lines);
      results.cases += 1;
      const label = `t${turn}l${lines}`;
      check(typeof ext === 'string', `${label} primitive string`);
      check(ext === stock, `${label} strict equality`);
      check(Object.is(ext, stock), `${label} Object.is`);
      check(ext.length === stock.length, `${label} length`);
      check(ext.startsWith('```ts\n'), `${label} prefix`);
      check(ext.endsWith(`ENDREPLY${String(turn).padStart(4, '0')}`), `${label} marker`);
      check(ext.indexOf('\u0000') === -1, `${label} no NUL`);
      for (let i = 0; i < stock.length; i += 1) {
        check(ext.charCodeAt(i) === stock.charCodeAt(i), `${label} code unit ${i}`);
      }
      const sampleOffsets = [0, 1, Math.floor(stock.length / 2), Math.max(0, stock.length - 1)];
      for (const offset of sampleOffsets) {
        check(ext.slice(offset, offset + 37) === stock.slice(offset, offset + 37), `${label} slice ${offset}`);
        check(ext.charAt(offset) === stock.charAt(offset), `${label} charAt ${offset}`);
      }
      check(
        crypto.createHash('sha256').update(ext, 'latin1').digest('hex') ===
          crypto.createHash('sha256').update(stock, 'latin1').digest('hex'),
        `${label} sha256 latin1`,
      );
      check(
        crypto.createHash('sha256').update(ext, 'utf8').digest('hex') ===
          crypto.createHash('sha256').update(stock, 'utf8').digest('hex'),
        `${label} sha256 utf8`,
      );
      check(JSON.stringify(ext) === JSON.stringify(stock), `${label} JSON.stringify`);
      check(
        Buffer.from(ext, 'latin1').equals(Buffer.from(stock, 'latin1')) &&
          Buffer.from(ext, 'utf16le').equals(Buffer.from(stock, 'utf16le')),
        `${label} Buffer bytes`,
      );
      const map = new Map([[stock, 1]]);
      check(map.get(ext) === 1, `${label} Map key equality`);
      check(new Set([stock, ext]).size === 1, `${label} Set equality`);
      check(ext + '!' === stock + '!', `${label} concat`);
      check(ext.indexOf('record_') === stock.indexOf('record_'), `${label} indexOf`);
      sameCapture(capture(() => encodeURIComponent(ext)), capture(() => encodeURIComponent(stock)), `${label} encodeURIComponent`);
      sameCapture(capture(() => ext.normalize('NFKC')), capture(() => stock.normalize('NFKC')), `${label} normalize`);
      if (lines === 10) {
        check(v8.deserialize(v8.serialize(ext)) === stock, `${label} v8 serialize`);
        check(structuredClone(ext) === stock, `${label} structuredClone`);
        check(JSON.parse(JSON.stringify(ext)) === stock, `${label} JSON parse roundtrip`);
        check(codeUnitsEqual(ext, stock), `${label} codeUnitsEqual`);
      }
      const after = parseStats(addon.stats());
      check(after.total_generated === before.total_generated + 1, `${label} generated count`);
      check(after.live_bytes === before.live_bytes + stock.length, `${label} live bytes charged`);
      check(after.live_strings === before.live_strings + 1, `${label} live strings`);
      check(after.live_bytes <= after.max_live_bytes, `${label} live cap`);
      check(after.copied_events === 0, `${label} no engine copied event`);
      heldBytes += stock.length;
      heldCount += 1;
      ext = null;
      // Track sum of live bytes across held external strings from this loop.
      const expectedLive = after.live_bytes;
      check(expectedLive >= 0, `${label} stats readable`);
    }
  }
  const mid = parseStats(addon.stats());
  check(mid.live_bytes <= heldBytes, 'live bytes bound by previously created bytes');
  check(mid.live_strings >= 0 && mid.live_strings <= heldCount, 'live strings bound');
  results.categories.push('differential-js');

  // Release all references in this loop (ext variables are out of scope) and
  // let GC finalize every external string.
  await forceGc(20);
  const released = await waitForStats(
    (stats) => stats.live_bytes === 0 && stats.live_strings === 0,
    addon,
    'all generated replies finalized',
  );
  check(released.total_released === released.total_generated, 'all generated replies released');
  results.final_stats = released;
  results.ok = true;
  process.stdout.write(
    `equivalence ok: ${results.checks} checks across ${results.cases} cases, ` +
      `released ${released.total_released}/${released.total_generated}\n`,
  );
}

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
    process.stderr.write(`equivalence FAILED: ${category}: ${error && error.stack ? error.stack : error}\n`);
  }
  writeJsonIfRequested(process.argv, results);
  process.exitCode = exitCode;
})();
