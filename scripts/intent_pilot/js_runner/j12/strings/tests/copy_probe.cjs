'use strict';

const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const {
  loadAddon,
  makePrivateDir,
  writeBacking,
  parseStats,
  memorySample,
  writeJsonIfRequested,
  forceGc,
} = require('./common.cjs');

const addon = loadAddon();
const results = {
  suite: 'copy_probe',
  ok: false,
  node: process.versions.node,
  napi: process.versions.napi,
  copied_flag_observed: 0,
  open_copy_cost: null,
  lengths: [],
  large: null,
  stock_reference: null,
  from_string_probe: null,
  conclusion: {},
  error: null,
};

function unitAt(index) {
  if (index % 4093 === 0) return 0xd800;
  if (index % 8191 === 0) return 0xdc00;
  return 0x4e00 + ((index * 37 + 11) % 256);
}

function delta(after, before, key) {
  return after[key] - before[key];
}

function stockStringFromPattern(units) {
  let chunks = [];
  for (let start = 0; start < units; start += 4096) {
    const end = Math.min(start + 4096, units);
    const chunkUnits = new Array(end - start);
    for (let i = start; i < end; i += 1) chunkUnits[i - start] = unitAt(i);
    chunks.push(String.fromCharCode.apply(null, chunkUnits));
  }
  const value = chunks.join('');
  chunks = null;
  return value;
}

async function waitForFinalizers(baselineFinalized, minDelta) {
  for (let attempt = 0; attempt < 60; attempt += 1) {
    await forceGc(2);
    const stats = parseStats(addon.global_stats());
    if (stats.finalized >= baselineFinalized + minDelta) return stats;
  }
  return parseStats(addon.global_stats());
}

async function waitForLiveBackings(target) {
  for (let attempt = 0; attempt < 60; attempt += 1) {
    await forceGc(2);
    if (parseStats(addon.global_stats()).live_backings === target) return;
  }
  if (parseStats(addon.global_stats()).live_backings !== target) {
    throw new Error('live backing count did not reach target');
  }
}

async function main() {
  const dir = makePrivateDir();
  let exitCode = 0;
  try {
    const largeUnits = 2 * 1024 * 1024; // 4 MiB of UTF-16LE
    let units = new Array(largeUnits);
    for (let i = 0; i < largeUnits; i += 1) units[i] = unitAt(i);
    const backing = path.join(dir, 'copy-probe-input.bin');
    writeBacking(backing, units, 0o400);
    units = null;
    const inputDigest = crypto.createHash('sha256').update(fs.readFileSync(backing)).digest('hex');
    const inputSize = fs.statSync(backing).size;
    await forceGc(8);

    // Charge the sealed memfd copy and its full resident shmem cost at open.
    const beforeOpen = memorySample();
    const handle = addon.open(backing);
    const afterOpen = memorySample();
    const openStats = parseStats(addon.stats(handle));
    const largeBytes = largeUnits * 2;
    if (!openStats.sealed || openStats.seals !== 15) throw new Error('open did not seal memfd');
    if (openStats.sealed_copy_bytes !== largeBytes) throw new Error('open copy bytes not charged');
    if (openStats.bytes !== largeBytes) throw new Error('open sealed backing size mismatch');
    const inputUnchanged =
      fs.statSync(backing).size === inputSize &&
      (fs.statSync(backing).mode & 0o7777) === 0o400 &&
      crypto.createHash('sha256').update(fs.readFileSync(backing)).digest('hex') === inputDigest;
    if (!inputUnchanged) throw new Error('input fixture changed by open');
    results.open_copy_cost = {
      source_bytes: inputSize,
      sealed_copy_bytes: openStats.sealed_copy_bytes,
      sealed_resident_bytes_charged: openStats.bytes,
      untouched_shmem_pages_charged: true,
      heap_used_delta_bytes: delta(afterOpen, beforeOpen, 'heap_used_bytes'),
      pss_anon_delta_kib: delta(afterOpen, beforeOpen, 'pss_anon_kib'),
      pss_file_delta_kib: delta(afterOpen, beforeOpen, 'pss_file_kib'),
      pss_shmem_delta_kib: delta(afterOpen, beforeOpen, 'pss_shmem_kib'),
      pss_delta_kib: delta(afterOpen, beforeOpen, 'pss_kib'),
      rss_delta_kib: delta(afterOpen, beforeOpen, 'rss_kib'),
      input_fixture_unchanged: inputUnchanged,
    };

    await forceGc(8);
    (() => {
      const warm = addon.external(handle, 0, 1024);
      if (warm.length !== 1024) throw new Error('warmup failed');
    })();
    await forceGc(8);

    const lengths = [1, 2, 4, 8, 12, 13, 16, 32, 64, 128, 256, 1024, 4096, 65536];
    for (const length of lengths) {
      await forceGc(8);
      const baseStats = parseStats(addon.global_stats());
      const before = memorySample();
      let value = addon.external(handle, 0, length);
      const created = memorySample();
      const ok = value.length === length && value.charCodeAt(length - 1) === unitAt(length - 1);
      const afterTouch = memorySample();
      await forceGc(4);
      const stable = memorySample();
      value = null;
      const statsAfter = await waitForFinalizers(baseStats.finalized, 1);
      const finalized = statsAfter.finalized - baseStats.finalized;
      const liveAfter = statsAfter.live_external;
      if (!ok) throw new Error(`copy probe content mismatch at length ${length}`);
      results.lengths.push({
        units: length,
        bytes: length * 2,
        content_ok: ok,
        finalized_delta: finalized,
        live_external_after_gc: liveAfter,
        create_heap_used_delta_bytes: delta(created, before, 'heap_used_bytes'),
        create_pss_anon_delta_kib: delta(created, before, 'pss_anon_kib'),
        create_pss_file_delta_kib: delta(created, before, 'pss_file_kib'),
        create_pss_shmem_delta_kib: delta(created, before, 'pss_shmem_kib'),
        touch_heap_used_delta_bytes: delta(afterTouch, before, 'heap_used_bytes'),
        stable_heap_used_delta_bytes: delta(stable, before, 'heap_used_bytes'),
        stable_pss_anon_delta_kib: delta(stable, before, 'pss_anon_kib'),
        stable_pss_file_delta_kib: delta(stable, before, 'pss_file_kib'),
        stable_pss_shmem_delta_kib: delta(stable, before, 'pss_shmem_kib'),
      });
      if (finalized < 1) throw new Error(`external resource was not finalized at length ${length}`);
      if (liveAfter !== 0) throw new Error(`live external ref remained at length ${length}`);
      if (statsAfter.copied !== 0) throw new Error('unexpected copied flag');
    }

    // Full-string native probe.
    await forceGc(10);
    const baseStats = parseStats(addon.global_stats());
    const beforeLarge = memorySample();
    let largeValue = addon.external(handle, 0, largeUnits);
    const afterCreate = memorySample();
    const edgesOk =
      largeValue.length === largeUnits &&
      largeValue.charCodeAt(0) === unitAt(0) &&
      largeValue.charCodeAt(largeUnits - 1) === unitAt(largeUnits - 1);
    const afterEdges = memorySample();
    let checksum = 0;
    let allCodesOk = true;
    for (let i = 0; i < largeUnits; i += 1) {
      const code = largeValue.charCodeAt(i);
      if (code !== unitAt(i)) {
        allCodesOk = false;
        break;
      }
      checksum = (checksum + code * ((i % 251) + 1)) >>> 0;
    }
    const afterFullRead = memorySample();
    await forceGc(4);
    const afterFullReadStable = memorySample();
    largeValue = null;
    const statsAfterLarge = await waitForFinalizers(baseStats.finalized, 1);
    const largeFinalized = statsAfterLarge.finalized - baseStats.finalized;
    const largeLiveAfter = statsAfterLarge.live_external;
    if (!edgesOk || !allCodesOk) throw new Error('large content mismatch');
    if (largeFinalized < 1 || largeLiveAfter !== 0) throw new Error('large string did not finalize');
    const nativeHeapDelta = delta(afterFullReadStable, beforeLarge, 'heap_used_bytes');
    const nativeAnonDelta = delta(afterFullReadStable, beforeLarge, 'pss_anon_kib');
    const nativeFileDelta = delta(afterFullReadStable, beforeLarge, 'pss_file_kib');
    const nativeShmemDelta = delta(afterFullReadStable, beforeLarge, 'pss_shmem_kib');
    results.large = {
      units: largeUnits,
      bytes: largeBytes,
      content_ok: allCodesOk && edgesOk,
      checksum_nonzero: checksum !== 0,
      finalized_delta: largeFinalized,
      live_external_after_gc: largeLiveAfter,
      create_heap_used_delta_bytes: delta(afterCreate, beforeLarge, 'heap_used_bytes'),
      create_pss_anon_delta_kib: delta(afterCreate, beforeLarge, 'pss_anon_kib'),
      create_pss_file_delta_kib: delta(afterCreate, beforeLarge, 'pss_file_kib'),
      create_pss_shmem_delta_kib: delta(afterCreate, beforeLarge, 'pss_shmem_kib'),
      edges_heap_used_delta_bytes: delta(afterEdges, beforeLarge, 'heap_used_bytes'),
      edges_pss_shmem_delta_kib: delta(afterEdges, beforeLarge, 'pss_shmem_kib'),
      full_read_heap_used_delta_bytes_before_gc: delta(afterFullRead, beforeLarge, 'heap_used_bytes'),
      full_read_heap_used_delta_bytes: nativeHeapDelta,
      full_read_pss_anon_delta_kib: nativeAnonDelta,
      full_read_pss_file_delta_kib: nativeFileDelta,
      full_read_pss_shmem_delta_kib: nativeShmemDelta,
      full_read_pss_delta_kib: delta(afterFullReadStable, beforeLarge, 'pss_kib'),
      full_read_rss_delta_kib: delta(afterFullReadStable, beforeLarge, 'rss_kib'),
      full_read_external_memory_delta_bytes: delta(afterFullReadStable, beforeLarge, 'v8_external_bytes'),
      sealed_resident_bytes_charged: openStats.bytes,
    };

    // Stock JS reference: chunked fromCharCode + join copies 4 MiB into V8 heap.
    await forceGc(10);
    const beforeStock = memorySample();
    let stockValue = stockStringFromPattern(largeUnits);
    await forceGc(6);
    const afterStock = memorySample();
    const stockContentOk =
      stockValue.length === largeUnits &&
      stockValue.charCodeAt(0) === unitAt(0) &&
      stockValue.charCodeAt(largeUnits - 1) === unitAt(largeUnits - 1);
    if (!stockContentOk) throw new Error('stock reference mismatch');
    const stockHeapDelta = delta(afterStock, beforeStock, 'heap_used_bytes');
    const stockAnonDelta = delta(afterStock, beforeStock, 'pss_anon_kib');
    const stockFileDelta = delta(afterStock, beforeStock, 'pss_file_kib');
    const stockShmemDelta = delta(afterStock, beforeStock, 'pss_shmem_kib');

    // fromString conversion cost while the stock primitive is still alive, then
    // drop the original and observe the sealed shmem cost vs V8 heap.
    const beforeFromString = memorySample();
    const beforeFromStats = parseStats(addon.global_stats());
    let converted = addon.fromString(stockValue);
    const afterFromString = memorySample();
    const afterFromStats = parseStats(addon.global_stats());
    if (converted !== stockValue) throw new Error('fromString equality failed');
    if (afterFromStats.from_string_external !== beforeFromStats.from_string_external + 1) {
      throw new Error('fromString did not create external primitive');
    }
    if (afterFromStats.live_backings !== beforeFromStats.live_backings + 1) {
      throw new Error('fromString backing not live');
    }
    if (afterFromStats.sealed_copy_bytes !== beforeFromStats.sealed_copy_bytes + largeBytes) {
      throw new Error('fromString sealed copy not charged');
    }
    let stockValueOriginal = stockValue;
    stockValue = null;
    await forceGc(10);
    const afterDropOriginal = memorySample();
    const afterDropOriginalStats = parseStats(addon.global_stats());
    if (afterDropOriginalStats.live_backings !== beforeFromStats.live_backings + 1) {
      throw new Error('fromString backing should remain live with converted string');
    }
    const convertedSampleOk =
      converted.length === largeUnits &&
      converted.charCodeAt(0) === unitAt(0) &&
      converted.charCodeAt(largeUnits - 1) === unitAt(largeUnits - 1);
    if (!convertedSampleOk) throw new Error('fromString converted content mismatch');
    converted = null;
    stockValueOriginal = null;
    await waitForLiveBackings(1);
    const afterDropConvertedStats = parseStats(addon.global_stats());
    results.stock_reference = {
      units: largeUnits,
      bytes: largeBytes,
      content_ok: stockContentOk,
      heap_used_delta_bytes: stockHeapDelta,
      pss_anon_delta_kib: stockAnonDelta,
      pss_file_delta_kib: stockFileDelta,
      pss_shmem_delta_kib: stockShmemDelta,
      pss_delta_kib: delta(afterStock, beforeStock, 'pss_kib'),
      rss_delta_kib: delta(afterStock, beforeStock, 'rss_kib'),
      external_memory_delta_bytes: delta(afterStock, beforeStock, 'v8_external_bytes'),
    };
    results.from_string_probe = {
      units: largeUnits,
      bytes: largeBytes,
      content_ok: convertedSampleOk,
      sealed_copy_bytes_delta:
        afterFromStats.sealed_copy_bytes - beforeFromStats.sealed_copy_bytes,
      live_backings_delta:
        afterFromStats.live_backings - beforeFromStats.live_backings,
      create_heap_used_delta_bytes: delta(afterFromString, beforeFromString, 'heap_used_bytes'),
      create_pss_anon_delta_kib: delta(afterFromString, beforeFromString, 'pss_anon_kib'),
      create_pss_file_delta_kib: delta(afterFromString, beforeFromString, 'pss_file_kib'),
      create_pss_shmem_delta_kib: delta(afterFromString, beforeFromString, 'pss_shmem_kib'),
      create_pss_delta_kib: delta(afterFromString, beforeFromString, 'pss_kib'),
      after_drop_original_heap_used_delta_bytes: delta(afterDropOriginal, beforeFromString, 'heap_used_bytes'),
      after_drop_original_pss_anon_delta_kib: delta(afterDropOriginal, beforeFromString, 'pss_anon_kib'),
      after_drop_original_pss_shmem_delta_kib: delta(afterDropOriginal, beforeFromString, 'pss_shmem_kib'),
      after_drop_original_pss_delta_kib: delta(afterDropOriginal, beforeFromString, 'pss_kib'),
      after_drop_converted_live_backings: afterDropConvertedStats.live_backings,
      final_live_backings: parseStats(addon.global_stats()).live_backings,
    };

    const beforeClose = parseStats(addon.global_stats());
    addon.close(handle);
    await forceGc(8);
    const finalStats = parseStats(addon.global_stats());
    results.copied_flag_observed = finalStats.copied;
    results.conclusion = {
      engine_copied_large_string:
        nativeHeapDelta > largeBytes / 4 || (largeFinalized === 0 && largeLiveAfter !== 0),
      finalizer_called_for_every_length: results.lengths.every((row) => row.finalized_delta >= 1),
      native_heap_growth_within_quarter_of_string: nativeHeapDelta < largeBytes / 4,
      stock_reference_grows_heap: stockHeapDelta > largeBytes / 2,
      open_sealed_copy_charged: results.open_copy_cost.sealed_copy_bytes === largeBytes,
      sealed_resident_bytes_charged_separately:
        results.open_copy_cost.sealed_resident_bytes_charged === largeBytes,
      input_fixture_unchanged_by_open: inputUnchanged,
      from_string_copy_charged:
        results.from_string_probe.sealed_copy_bytes_delta === largeBytes,
    };
    if (results.copied_flag_observed !== 0) throw new Error('copied flag was set');
    if (!results.conclusion.finalizer_called_for_every_length) throw new Error('missing finalizer');
    if (!results.conclusion.native_heap_growth_within_quarter_of_string) {
      throw new Error('native string grew heap like a copy');
    }
    if (!results.conclusion.stock_reference_grows_heap) {
      throw new Error('stock reference did not grow heap as expected');
    }
    if (finalStats.live_backings !== 0 || finalStats.mapped_bytes !== 0) {
      throw new Error('sealed backing not released after close/gc');
    }
    if (beforeClose.live_backings !== 1) throw new Error('unexpected pre-close backing count');
    results.ok = true;
    process.stdout.write(
      `copy_probe ok: open copy ${results.open_copy_cost.sealed_copy_bytes} B / ` +
        `resident charge ${results.open_copy_cost.sealed_resident_bytes_charged} B ` +
        `(PSS shmem +${results.open_copy_cost.pss_shmem_delta_kib} KiB); ` +
        `native heap delta ${nativeHeapDelta} B vs stock ${stockHeapDelta} B\n`,
    );
  } catch (error) {
    exitCode = 1;
    results.error = {
      name: error && error.name,
      message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
    };
    process.stderr.write(`copy_probe FAILED: ${error && error.stack ? error.stack : error}\n`);
  } finally {
    try {
      fs.rmSync(dir, { recursive: true, force: true });
    } catch (_) {
      // Best-effort cleanup.
    }
  }
  writeJsonIfRequested(process.argv, results);
  process.exitCode = exitCode;
}

main();
