'use strict';

const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const {
  loadAddon,
  makePrivateDir,
  writeJsonIfRequested,
  memorySample,
  forceGc,
  parseStats,
} = require('../tests/common.cjs');

function argValue(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  if (index < 0) return fallback;
  const value = process.argv[index + 1];
  if (value === undefined) throw new Error(`missing value for --${name}`);
  return value;
}

const config = {
  scenario: argValue('scenario', 'stock'), // stock | stock-reuse | native
  content: argValue('content', 'repeated'), // repeated | unique
  retention: argValue('retention', 'retained'), // retained | bounded
  turns: Number(argValue('turns', '650')),
  lines: Number(argValue('lines', '1000')),
  lineUnits: Number(argValue('line-units', '64')),
  viewportUnits: Number(argValue('viewport-units', '1920')),
  boundedTurns: Number(argValue('bounded-turns', '8')),
};
if (!['stock', 'stock-reuse', 'native'].includes(config.scenario)) throw new Error('bad scenario');
if (!['repeated', 'unique'].includes(config.content)) throw new Error('bad content');
if (!['retained', 'bounded'].includes(config.retention)) throw new Error('bad retention');
if (config.scenario === 'stock-reuse' && config.content === 'unique') {
  throw new Error('stock-reuse requires repeated content');
}
if (!Number.isInteger(config.turns) || config.turns < 1) throw new Error('bad turns');
if (!Number.isInteger(config.lines) || config.lines < 1) throw new Error('bad lines');
if (!Number.isInteger(config.lineUnits) || config.lineUnits < 2) throw new Error('bad line units');
if (!Number.isInteger(config.viewportUnits) || config.viewportUnits < 1) throw new Error('bad viewport');
const blockUnits = config.lines * config.lineUnits;
const blockBytes = blockUnits * 2;
if (config.viewportUnits > blockUnits) throw new Error('viewport larger than block');
if (!Number.isInteger(config.boundedTurns) || config.boundedTurns < 1) throw new Error('bad bounded turns');

const uniqueContent = config.content === 'unique';
const retained = config.retention === 'retained';

// Genuinely distinct blocks: 251 is invertible modulo 4096, and seed < 650, so
// the first code unit of each turn is unique and full SHA-256 hashes are checked
// to be distinct during setup.
function fillBlock(blockUnitsView, turnIndex) {
  const seed = uniqueContent ? turnIndex : 0;
  let position = 0;
  for (let line = 0; line < config.lines; line += 1) {
    const base = (seed * 251 + line * 131) % 0x1000;
    for (let col = 0; col < config.lineUnits - 1; col += 1) {
      blockUnitsView[position] = 0x4e00 + ((base + col * 17) % 0x1000);
      position += 1;
    }
    blockUnitsView[position] = 0x000a;
    position += 1;
  }
}

function expectedUnit(turnIndex, unitIndex) {
  const line = Math.floor(unitIndex / config.lineUnits);
  const col = unitIndex % config.lineUnits;
  if (col === config.lineUnits - 1) return 0x000a;
  const seed = uniqueContent ? turnIndex : 0;
  const base = (seed * 251 + line * 131) % 0x1000;
  return 0x4e00 + ((base + col * 17) % 0x1000);
}

function writeAll(fd, buffer) {
  let offset = 0;
  while (offset < buffer.length) {
    const written = fs.writeSync(fd, buffer, offset, buffer.length - offset);
    if (written <= 0) throw new Error('short write');
    offset += written;
  }
}

function makePeak(base) {
  const peak = {};
  for (const key of Object.keys(base)) peak[key] = base[key];
  return peak;
}

function updatePeak(peak, sample) {
  for (const key of Object.keys(peak)) {
    if (typeof sample[key] === 'number' && sample[key] > peak[key]) peak[key] = sample[key];
  }
}

function sha256Buffer(buffer) {
  return crypto.createHash('sha256').update(buffer).digest('hex');
}

function sha256File(filePath) {
  const hash = crypto.createHash('sha256');
  const fd = fs.openSync(filePath, 'r');
  const buffer = Buffer.allocUnsafe(1024 * 1024);
  try {
    for (;;) {
      const read = fs.readSync(fd, buffer, 0, buffer.length, null);
      if (read <= 0) break;
      hash.update(buffer.subarray(0, read));
    }
  } finally {
    fs.closeSync(fd);
  }
  return hash.digest('hex');
}

function memoryDelta(after, before) {
  return {
    pss_kib: after.pss_kib - before.pss_kib,
    rss_kib: after.rss_kib - before.rss_kib,
    pss_anon_kib: after.pss_anon_kib - before.pss_anon_kib,
    pss_file_kib: after.pss_file_kib - before.pss_file_kib,
    pss_shmem_kib: after.pss_shmem_kib - before.pss_shmem_kib,
    heap_used_bytes: after.heap_used_bytes - before.heap_used_bytes,
    external_bytes: after.external_bytes - before.external_bytes,
  };
}

async function main() {
  const dir = makePrivateDir();
  let exitCode = 0;
  const result = {
    scenario: config.scenario,
    content: config.content,
    retention: config.retention,
    turns: config.turns,
    lines: config.lines,
    line_units: config.lineUnits,
    block_units: blockUnits,
    block_bytes: blockBytes,
    viewport_units: config.viewportUnits,
    bounded_turns: config.boundedTurns,
    node: process.versions.node,
    napi: process.versions.napi,
    ok: false,
    content_ok: false,
    content_hashes: null,
    samples: 0,
    elapsed_ms: {},
    copies: {},
    backing_file_bytes: 0,
    mapped_bytes: 0,
    sealed_backing: null,
    open_copy_cost: null,
    input_fixture_unchanged: null,
    addon_stats: null,
    global_final: null,
    baseline: null,
    peak: null,
    end_before_gc: null,
    end_after_gc: null,
    end_after_release: null,
    error: null,
  };
  try {
    const block = new Uint16Array(blockUnits);
    const blockBuffer = Buffer.from(block.buffer, block.byteOffset, block.byteLength);
    const addon = config.scenario === 'native' ? loadAddon() : null;
    const setupStart = process.hrtime.bigint();
    const seenHashes = new Set();
    let backing = null;
    let handle = null;
    let fd = null;
    let inputDigestBefore = null;
    let shared = null;
    let setupStringCopyBytes = 0;
    let openMs = 0;

    if (config.scenario === 'native') {
      backing = path.join(dir, 'bench-input.bin');
      fd = fs.openSync(backing, 'wx', 0o600);
    }
    const prepareTurn = (turnIndex) => {
      fillBlock(block, turnIndex);
      const digest = sha256Buffer(blockBuffer);
      if (seenHashes.has(digest)) throw new Error(`duplicate content hash at turn ${turnIndex}`);
      seenHashes.add(digest);
      if (fd !== null) writeAll(fd, blockBuffer);
    };
    if (uniqueContent) {
      for (let turn = 0; turn < config.turns; turn += 1) prepareTurn(turn);
    } else {
      prepareTurn(0);
    }
    if (fd !== null) {
      try {
        fs.fsyncSync(fd);
      } finally {
        fs.closeSync(fd);
        fd = null;
      }
      fs.chmodSync(backing, 0o400);
      result.backing_file_bytes = fs.statSync(backing).size;
      inputDigestBefore = sha256File(backing);
    }
    if (config.scenario === 'native') {
      if (ensuredDistinctHashes(seenHashes, uniqueContent, config.turns) !== true) {
        throw new Error('content hash distinctness check failed');
      }
      await forceGc(4);
      const beforeOpen = memorySample();
      const openStart = process.hrtime.bigint();
      handle = addon.open(backing);
      openMs = Number(process.hrtime.bigint() - openStart) / 1e6;
      const afterOpen = memorySample();
      const openStats = parseStats(addon.stats(handle));
      if (!openStats.sealed || openStats.seals !== 15) throw new Error('sealed memfd not applied');
      if (openStats.sealed_copy_bytes !== result.backing_file_bytes) {
        throw new Error('sealed copy bytes mismatch');
      }
      if (openStats.bytes !== result.backing_file_bytes) throw new Error('sealed mapping size mismatch');
      const inputDigestAfter = sha256File(backing);
      result.input_fixture_unchanged =
        inputDigestAfter === inputDigestBefore &&
        fs.statSync(backing).size === result.backing_file_bytes &&
        (fs.statSync(backing).mode & 0o7777) === 0o400;
      if (!result.input_fixture_unchanged) throw new Error('input fixture changed by open');
      result.open_copy_cost = {
        source_bytes: result.backing_file_bytes,
        sealed_copy_bytes: openStats.sealed_copy_bytes,
        sealed_resident_bytes_charged: openStats.bytes,
        untouched_shmem_pages_charged: true,
        open_ms: Number(openMs.toFixed(3)),
        heap_used_delta_bytes: afterOpen.heap_used_bytes - beforeOpen.heap_used_bytes,
        pss_anon_delta_kib: afterOpen.pss_anon_kib - beforeOpen.pss_anon_kib,
        pss_file_delta_kib: afterOpen.pss_file_kib - beforeOpen.pss_file_kib,
        pss_shmem_delta_kib: afterOpen.pss_shmem_kib - beforeOpen.pss_shmem_kib,
        pss_delta_kib: afterOpen.pss_kib - beforeOpen.pss_kib,
        rss_delta_kib: afterOpen.rss_kib - beforeOpen.rss_kib,
        input_fixture_unchanged: result.input_fixture_unchanged,
      };
      result.mapped_bytes = openStats.bytes;
      result.addon_stats = openStats;
    } else {
      if (ensuredDistinctHashes(seenHashes, uniqueContent, config.turns) !== true) {
        throw new Error('content hash distinctness check failed');
      }
    }
    result.content_hashes = {
      requested_distinct: uniqueContent ? config.turns : 1,
      verified_distinct: seenHashes.size,
      verified: seenHashes.size === (uniqueContent ? config.turns : 1),
      checked_via_sha256: true,
    };

    if (config.scenario === 'stock-reuse') {
      fillBlock(block, 0);
      shared = blockBuffer.toString('utf16le');
      setupStringCopyBytes = blockBytes;
      if (shared.length !== blockUnits) throw new Error('reuse baseline length mismatch');
    }
    const setupMs = Number(process.hrtime.bigint() - setupStart) / 1e6;
    await forceGc(8);
    const baseline = memorySample();
    result.baseline = baseline;
    const peak = makePeak(baseline);
    let samples = 1;
    const kept = retained ? new Array(config.turns) : new Array(config.boundedTurns);
    let viewportChecksum = 0;
    let contentOk = true;
    const turnsStart = process.hrtime.bigint();
    for (let turn = 0; turn < config.turns; turn += 1) {
      let value;
      if (config.scenario === 'stock') {
        if (uniqueContent) fillBlock(block, turn);
        value = blockBuffer.toString('utf16le');
      } else if (config.scenario === 'stock-reuse') {
        value = shared;
      } else {
        const offsetUnits = uniqueContent ? turn * blockUnits : 0;
        value = addon.external(handle, offsetUnits, blockUnits);
      }
      const viewportStart = (turn * 7919) % (blockUnits - config.viewportUnits);
      const viewport = value.slice(viewportStart, viewportStart + config.viewportUnits);
      if (viewport.length !== config.viewportUnits) contentOk = false;
      if (
        viewport.charCodeAt(0) !== expectedUnit(turn, viewportStart) ||
        viewport.charCodeAt(Math.floor(config.viewportUnits / 2)) !==
          expectedUnit(turn, viewportStart + Math.floor(config.viewportUnits / 2)) ||
        viewport.charCodeAt(config.viewportUnits - 1) !==
          expectedUnit(turn, viewportStart + config.viewportUnits - 1)
      ) {
        contentOk = false;
      }
      for (let i = 0; i < viewport.length; i += 1) {
        viewportChecksum = (viewportChecksum * 33 + viewport.charCodeAt(i)) >>> 0;
      }
      if (retained) kept[turn] = value;
      else kept[turn % config.boundedTurns] = value;
      value = null;
      const sample = memorySample();
      updatePeak(peak, sample);
      samples += 1;
    }
    const turnsMs = Number(process.hrtime.bigint() - turnsStart) / 1e6;
    const endBeforeGc = memorySample();
    updatePeak(peak, endBeforeGc);
    samples += 1;

    let addonStats = null;
    if (config.scenario === 'native') {
      addonStats = parseStats(addon.stats(handle));
      if (!addonStats.sealed || addonStats.seals !== 15) throw new Error('backing lost seals');
      if (addonStats.sealed_copy_bytes !== result.backing_file_bytes) {
        throw new Error('backing copy accounting mismatch');
      }
    }

    const gcStart = process.hrtime.bigint();
    await forceGc(4);
    const gcMs = Number(process.hrtime.bigint() - gcStart) / 1e6;
    const endAfterGc = memorySample();
    samples += 1;

    kept.length = 0;
    shared = null;
    if (config.scenario === 'native') {
      addon.close(handle);
      handle = null;
      await forceGc(6);
      result.global_final = parseStats(addon.global_stats());
    } else {
      await forceGc(4);
    }
    const endAfterRelease = memorySample();

    result.content_ok = contentOk && viewportChecksum !== 0;
    result.samples = samples;
    result.peak = peak;
    result.end_before_gc = endBeforeGc;
    result.end_after_gc = endAfterGc;
    result.end_after_release = endAfterRelease;
    result.elapsed_ms = {
      setup: Number(setupMs.toFixed(3)),
      turns: Number(turnsMs.toFixed(3)),
      final_gc: Number(gcMs.toFixed(3)),
    };
    const inputFixtureWriteBytes =
      config.scenario === 'native' ? result.backing_file_bytes : 0;
    const sealedCopyBytes =
      config.scenario === 'native' ? addonStats.sealed_copy_bytes : 0;
    const sealedResidentBytesCharged =
      config.scenario === 'native' ? addonStats.bytes : 0;
    const turnCopyBytes =
      config.scenario === 'native'
        ? addonStats.copied_units * 2
        : config.scenario === 'stock'
          ? config.turns * blockBytes
          : 0;
    result.copies = {
      input_fixture_write_bytes: inputFixtureWriteBytes,
      sealed_copy_bytes: sealedCopyBytes,
      setup_string_copy_bytes: setupStringCopyBytes,
      per_turn_stock_output_bytes: config.scenario === 'stock' ? blockBytes : 0,
      turn_output_copy_bytes: turnCopyBytes,
      stock_logical_turn_copies: config.scenario === 'stock' ? config.turns * blockBytes : 0,
      engine_copied_units_from_api:
        config.scenario === 'native' ? addonStats.copied_units : 0,
      total_logical_copy_bytes:
        inputFixtureWriteBytes + sealedCopyBytes + setupStringCopyBytes + turnCopyBytes,
      retained_logical_content_bytes: retained
        ? config.turns * blockBytes
        : config.boundedTurns * blockBytes,
    };
    result.sealed_backing =
      config.scenario === 'native'
        ? {
            input_fixture_bytes: result.backing_file_bytes,
            sealed_copy_bytes: addonStats.sealed_copy_bytes,
            sealed_mapped_bytes: addonStats.bytes,
            sealed_resident_bytes_charged: sealedResidentBytesCharged,
            untouched_shmem_pages_charged: true,
            peak_pss_shmem_kib: peak.pss_shmem_kib,
            baseline_pss_shmem_kib: baseline.pss_shmem_kib,
            final_released: result.global_final.mapped_bytes === 0,
          }
        : null;
    result.addon_stats = addonStats;
    if (!result.content_ok) throw new Error('viewport content check failed');
    if (!result.content_hashes.verified) throw new Error('content hashes not distinct');
    if (config.scenario === 'native') {
      if (result.global_final.mapped_bytes !== 0) throw new Error('mapping not released');
      if (result.global_final.live_external !== 0) throw new Error('external refs not released');
      if (result.global_final.copied !== 0) throw new Error('engine reported copy');
      if (result.global_final.sealed_copy_bytes < addonStats.sealed_copy_bytes) {
        throw new Error('sealed copy bytes missing');
      }
    }
    result.ok = true;
    result.error = null;
    process.stdout.write(
      `${config.scenario}/${config.content}/${config.retention}: ` +
        `peakPSS=${peak.pss_kib}KiB peakAnon=${peak.pss_anon_kib}KiB ` +
        `peakFile=${peak.pss_file_kib}KiB peakShmem=${peak.pss_shmem_kib}KiB ` +
        `sealedCharge=${sealedResidentBytesCharged}B heap=${peak.heap_used_bytes}B ` +
        `hashes=${seenHashes.size} elapsed=${turnsMs.toFixed(0)}ms\n`,
    );
  } catch (error) {
    exitCode = 1;
    result.error = {
      name: error && error.name,
      message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
    };
    process.stderr.write(`scenario FAILED: ${error && error.stack ? error.stack : error}\n`);
  } finally {
    try {
      fs.rmSync(dir, { recursive: true, force: true });
    } catch (_) {
      // Best-effort cleanup.
    }
  }
  writeJsonIfRequested(process.argv, result);
  process.exitCode = exitCode;
}

function ensuredDistinctHashes(seenHashes, uniqueContent, turns) {
  return seenHashes.size === (uniqueContent ? turns : 1);
}

main();
