'use strict';

const crypto = require('crypto');
const v8 = require('v8');
const {
  loadCopyAddon,
  loadExternalAddon,
  parseStats,
  writeJsonIfRequested,
  forceGc,
  stockBufferReply,
  stockJoinReply,
} = require('../lib.cjs');

const copy = loadCopyAddon();
const external = loadExternalAddon();
const results = {
  suite: 'equivalence',
  ok: false,
  checks: 0,
  cases: 0,
  categories: [],
  node: process.versions.node,
  napi: process.versions.napi,
  copy_capabilities: JSON.parse(copy.capabilities()),
  external_capabilities: JSON.parse(external.capabilities()),
  final_copy_stats: null,
  error: null,
};
let category = 'setup';

function check(condition, label) {
  results.checks += 1;
  if (!condition) throw new Error(`equivalence failure [${category}]: ${label}`);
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
  check(results.copy_capabilities.copy_api === 'napi_create_string_latin1', 'copy api');
  check(results.copy_capabilities.copied_into_v8 === true, 'copy into v8');
  check(results.copy_capabilities.external_string === false, 'copy not external string');
  check(results.copy_capabilities.file_backing === false, 'copy no file backing');
  check(results.copy_capabilities.sibling_formatter === 'j13_direct', 'sibling formatter');
  check(results.copy_capabilities.module_api_version === 8, 'copy module api version');
  check(results.external_capabilities.external_string_latin1 === true, 'external control capability');
  const start = parseStats(copy.stats());
  check(start.live_box_bytes === 0 && start.live_box_strings === 0, 'copy starts with zero live Box');
  const buffer = Buffer.allocUnsafe(65536);
  const turns = [0, 1, 7, 9, 10, 12, 42, 99, 100, 649, 999, 1000, 9999];
  const linesList = [0, 1, 2, 3, 10, 1000];
  let expectedCalls = 0;
  let expectedCopiedBytes = 0;
  let expectedPeakTemp = start.peak_temp_box_bytes;

  category = 'exact-differential';
  for (const turn of turns) {
    for (const lines of linesList) {
      const before = parseStats(copy.stats());
      let copyValue = copy.reply(turn, lines);
      const copyAfter = parseStats(copy.stats());
      let externalValue = external.reply(turn, lines);
      const stockJoin = stockJoinReply(turn, lines);
      const stockBuffer = stockBufferReply(turn, lines, buffer);
      results.cases += 1;
      const label = `t${turn}l${lines}`;
      check(typeof copyValue === 'string', `${label} copy primitive`);
      check(copyValue === stockJoin, `${label} copy == stock join`);
      check(copyValue === stockBuffer, `${label} copy == stock buffer`);
      check(copyValue === externalValue, `${label} copy == external`);
      check(copyValue.length === stockJoin.length, `${label} length`);
      check(copyValue.startsWith('```ts\n'), `${label} prefix`);
      check(copyValue.endsWith(`ENDREPLY${String(turn).padStart(4, '0')}`), `${label} marker`);
      for (let i = 0; i < stockJoin.length; i += 1) {
        check(copyValue.charCodeAt(i) === stockJoin.charCodeAt(i), `${label} code unit ${i}`);
      }
      const offset = Math.max(0, Math.floor(stockJoin.length / 3));
      check(copyValue.slice(offset, offset + 37) === stockJoin.slice(offset, offset + 37), `${label} slice`);
      check(
        crypto.createHash('sha256').update(copyValue, 'latin1').digest('hex') ===
          crypto.createHash('sha256').update(stockJoin, 'latin1').digest('hex'),
        `${label} sha256 latin1`,
      );
      check(JSON.stringify(copyValue) === JSON.stringify(stockJoin), `${label} JSON`);
      check(
        Buffer.from(copyValue, 'latin1').equals(Buffer.from(stockJoin, 'latin1')) &&
          Buffer.from(copyValue, 'utf16le').equals(Buffer.from(stockJoin, 'utf16le')),
        `${label} Buffer bytes`,
      );
      const map = new Map([[stockJoin, 1]]);
      check(map.get(copyValue) === 1, `${label} Map key`);
      check(new Set([stockJoin, copyValue]).size === 1, `${label} Set equality`);
      check(copyValue + '!' === stockJoin + '!', `${label} concat`);
      sameCapture(capture(() => encodeURIComponent(copyValue)), capture(() => encodeURIComponent(stockJoin)), `${label} encodeURIComponent`);
      sameCapture(capture(() => copyValue.normalize('NFKC')), capture(() => stockJoin.normalize('NFKC')), `${label} normalize`);
      if (lines === 10) {
        check(v8.deserialize(v8.serialize(copyValue)) === stockJoin, `${label} v8 serialize`);
        check(structuredClone(copyValue) === stockJoin, `${label} structuredClone`);
        check(JSON.parse(JSON.stringify(copyValue)) === stockJoin, `${label} JSON roundtrip`);
      }
      expectedCalls += 1;
      expectedCopiedBytes += stockJoin.length;
      if (stockJoin.length > expectedPeakTemp) expectedPeakTemp = stockJoin.length;
      check(copyAfter.live_box_bytes === 0, `${label} live Box released before return`);
      check(copyAfter.live_box_strings === 0, `${label} live Box string count zero`);
      check(copyAfter.copy_calls === before.copy_calls + 1, `${label} copy call count`);
      check(copyAfter.total_copied_bytes === before.total_copied_bytes + stockJoin.length, `${label} copied bytes accounting`);
      check(copyAfter.total_generated === before.total_generated + 1, `${label} generated count`);
      check(copyAfter.total_generated_bytes === before.total_generated_bytes + stockJoin.length, `${label} generated bytes`);
      check(copyAfter.total_released === before.total_released + 1, `${label} released count`);
      check(copyAfter.peak_temp_box_bytes === expectedPeakTemp, `${label} peak temp Box backing`);
      check(copyAfter.copied_events === 0, `${label} no copied event flag`);
      copyValue = null;
      externalValue = null;
    }
  }
  results.categories.push('exact-differential');

  category = 'final-copy-accounting';
  const finalStats = parseStats(copy.stats());
  check(finalStats.live_box_bytes === 0 && finalStats.live_box_strings === 0, 'final live Box zero');
  check(finalStats.copy_calls === start.copy_calls + expectedCalls, 'total copy calls');
  check(finalStats.total_copied_bytes === start.total_copied_bytes + expectedCopiedBytes, 'total copied bytes');
  check(finalStats.total_generated === start.total_generated + expectedCalls, 'total generated');
  check(finalStats.total_generated_bytes === start.total_generated_bytes + expectedCopiedBytes, 'total generated bytes');
  check(finalStats.total_released === start.total_released + expectedCalls, 'total released');
  check(finalStats.peak_temp_box_bytes === expectedPeakTemp, 'final peak temp Box');
  check(finalStats.copied_events === 0, 'copied events zero');
  results.final_copy_stats = finalStats;
  await forceGc(4);
  results.categories.push('final-copy-accounting');
  results.ok = true;
  process.stdout.write(
    `equivalence ok: ${results.checks} checks across ${results.cases} cases; ` +
      `peak temp Box ${finalStats.peak_temp_box_bytes} B, copied ${finalStats.total_copied_bytes} B, live Box 0\n`,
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
