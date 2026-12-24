'use strict';

const {
  loadAddon,
  parseStats,
  memorySample,
  makePeak,
  updatePeak,
  writeJsonIfRequested,
  forceGc,
  expectedLength,
  stockBufferReply,
} = require('./lib.cjs');

function argValue(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  if (index < 0) return fallback;
  const value = process.argv[index + 1];
  if (value === undefined) throw new Error(`missing value for --${name}`);
  return value;
}

const config = {
  impl: argValue('impl', 'native'), // native | js_buffer
  yieldMode: argValue('yield-mode', 'sync'), // sync | immediate
  measurement: argValue('measurement', 'timing'), // timing | memory
  turns: Number(argValue('turns', '650')),
  lines: Number(argValue('lines', '1000')),
  viewportUnits: Number(argValue('viewport-units', '1920')),
  boundedTurns: Number(argValue('bounded-turns', '8')),
};
if (!['native', 'js_buffer'].includes(config.impl)) throw new Error('bad impl');
if (!['sync', 'immediate'].includes(config.yieldMode)) throw new Error('bad yield mode');
if (!['timing', 'memory'].includes(config.measurement)) throw new Error('bad measurement');
if (!Number.isInteger(config.turns) || config.turns < 1) throw new Error('bad turns');
if (!Number.isInteger(config.lines) || config.lines < 0 || config.lines > 1000) {
  throw new Error('bad lines');
}
if (!Number.isInteger(config.viewportUnits) || config.viewportUnits < 1) {
  throw new Error('bad viewport');
}
if (config.boundedTurns !== 8) throw new Error('bounded 8 only');
const boundedTurns = 8;

function yieldImmediateOnce() {
  return new Promise((resolve) => setImmediate(resolve));
}

function delta(after, before, key) {
  return after[key] - before[key];
}

async function main() {
  const result = {
    suite: 'async_control_scenario',
    impl: config.impl,
    yield_mode: config.yieldMode,
    measurement: config.measurement,
    turns: config.turns,
    lines: config.lines,
    retention: 'bounded',
    bounded_turns: boundedTurns,
    ring_window: boundedTurns,
    viewport_units: config.viewportUnits,
    yield_per_turn: config.yieldMode === 'immediate' ? 1 : 0,
    forced_gc_during_turns: false,
    memory_sampling_in_loop: config.measurement === 'memory',
    ok: false,
    content_ok: false,
    distinct_turn_markers: 0,
    yield_awaits: 0,
    capacity_errors_during_turns: 0,
    generation_error_events: [],
    output_bytes_total: 0,
    elapsed_ms: {},
    timing_scope: null,
    baseline: null,
    peak: null,
    end_before_gc: null,
    end_after_gc: null,
    samples: 0,
    native_stats: null,
    finalization: null,
    error: null,
  };
  let exitCode = 0;
  try {
    const setupStart = process.hrtime.bigint();
    const addon = config.impl === 'native' ? loadAddon() : null;
    let buffer = null;
    if (config.impl === 'js_buffer') buffer = Buffer.allocUnsafe(65536);
    if (addon) {
      const capabilities = JSON.parse(addon.capabilities());
      if (!capabilities.external_string_latin1 || capabilities.max_lines !== 1000) {
        throw new Error('unexpected direct addon capability');
      }
    }
    const startStats = addon ? parseStats(addon.stats()) : null;
    let baseline = null;
    let peak = null;
    let samples = 0;
    if (config.measurement === 'memory') {
      await forceGc(8);
      baseline = memorySample();
      peak = makePeak(baseline);
      samples = 1;
    }
    const setupMs = Number(process.hrtime.bigint() - setupStart) / 1e6;

    const kept = new Array(boundedTurns);
    const markers = new Set();
    let contentOk = true;
    let viewportChecksum = 0;
    let outputBytes = 0;
    let livePeak = 0;
    let liveStringsPeak = 0;
    let nativeStatsEnd = null;
    let nativeStatsEndOfTurns = null;
    const turnsStart = process.hrtime.bigint();
    for (let turn = 0; turn < config.turns; turn += 1) {
      let value;
      try {
        value =
          config.impl === 'native'
            ? addon.reply(turn, config.lines)
            : stockBufferReply(turn, config.lines, buffer);
      } catch (error) {
        if (error instanceof RangeError) result.capacity_errors_during_turns += 1;
        result.generation_error_events.push({
          turn,
          name: error && error.name,
          message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
        });
        contentOk = false;
        break;
      }
      const marker = `ENDREPLY${String(turn).padStart(4, '0')}`;
      if (value.length !== expectedLength(turn, config.lines)) contentOk = false;
      if (config.lines > 0 && !value.startsWith('```ts\nconst record_')) contentOk = false;
      if (!value.endsWith(marker)) contentOk = false;
      if (markers.has(marker)) contentOk = false;
      markers.add(marker);
      outputBytes += value.length;
      if (value.length > config.viewportUnits) {
        const offset = (turn * 7919) % (value.length - config.viewportUnits);
        let viewport = value.slice(offset, offset + config.viewportUnits);
        if (viewport.length !== config.viewportUnits) contentOk = false;
        for (let i = 0; i < viewport.length; i += 1) {
          viewportChecksum = (viewportChecksum * 33 + viewport.charCodeAt(i)) >>> 0;
        }
        viewport = null;
      } else {
        contentOk = false;
      }
      kept[turn % boundedTurns] = value;
      value = null;

      if (config.yieldMode === 'immediate') {
        await yieldImmediateOnce();
        result.yield_awaits += 1;
      }
      if (config.measurement === 'memory') {
        if (addon) {
          const stats = parseStats(addon.stats());
          if (stats.live_bytes > livePeak) livePeak = stats.live_bytes;
          if (stats.live_strings > liveStringsPeak) liveStringsPeak = stats.live_strings;
          if (stats.live_bytes > stats.max_live_bytes) contentOk = false;
          nativeStatsEndOfTurns = stats;
        }
        const sample = memorySample();
        updatePeak(peak, sample);
        samples += 1;
      }
    }
    const turnsMs = Number(process.hrtime.bigint() - turnsStart) / 1e6;

    // Timing-only: read stats once here, outside the timed loop. Memory runs:
    // sample end state before cleanup, then cleanup GC after turns.
    let endBeforeGc = null;
    let endAfterGc = null;
    let cleanupMs = 0;
    if (config.measurement === 'memory') {
      endBeforeGc = memorySample();
      updatePeak(peak, endBeforeGc);
      samples += 1;
      const beforeCleanup = addon ? parseStats(addon.stats()) : null;
      const cleanupStart = process.hrtime.bigint();
      kept.length = 0;
      await forceGc(4);
      if (addon) {
        for (let pass = 0; pass < 50; pass += 1) {
          const stats = parseStats(addon.stats());
          if (stats.live_bytes === 0 && stats.live_strings === 0) break;
          await forceGc(2);
        }
      }
      cleanupMs = Number(process.hrtime.bigint() - cleanupStart) / 1e6;
      endAfterGc = memorySample();
      samples += 1;
      nativeStatsEnd = addon ? parseStats(addon.stats()) : null;
      if (addon) {
        result.native_stats = {
          live_bytes_peak: livePeak,
          live_strings_peak: liveStringsPeak,
          live_bytes_end_of_turns: nativeStatsEndOfTurns.live_bytes,
          live_strings_end_of_turns: nativeStatsEndOfTurns.live_strings,
          live_bytes_at_end_before_cleanup: beforeCleanup.live_bytes,
          live_strings_at_end_before_cleanup: beforeCleanup.live_strings,
          generated_during_turns: nativeStatsEndOfTurns.total_generated - startStats.total_generated,
          generated_bytes_during_turns:
            nativeStatsEndOfTurns.total_generated_bytes - startStats.total_generated_bytes,
          released_during_turns: nativeStatsEndOfTurns.total_released - startStats.total_released,
          released_after_turns_cleanup: nativeStatsEnd.total_released - nativeStatsEndOfTurns.total_released,
          final_live_bytes: nativeStatsEnd.live_bytes,
          final_live_strings: nativeStatsEnd.live_strings,
          final_total_generated: nativeStatsEnd.total_generated,
          final_total_released: nativeStatsEnd.total_released,
          copied_events: nativeStatsEnd.copied_events,
          max_live_bytes: nativeStatsEnd.max_live_bytes,
          stats_sampled_each_turn: true,
        };
        result.finalization = {
          during_turns_count: result.native_stats.released_during_turns,
          during_turns_occurred: result.native_stats.released_during_turns > 0,
          after_turns_count: result.native_stats.released_after_turns_cleanup,
          after_turns_occurred: result.native_stats.released_after_turns_cleanup > 0,
        };
        if (nativeStatsEnd.live_bytes !== 0 || nativeStatsEnd.live_strings !== 0) {
          throw new Error('native live bytes remain after cleanup');
        }
      }
      result.baseline = baseline;
      result.peak = peak;
      result.end_before_gc = endBeforeGc;
      result.end_after_gc = endAfterGc;
      result.samples = samples;
      result.timing_scope =
        'memory run: generation+viewport includes per-turn stats/smaps sampling; not used for timing comparison';
    } else {
      // Timing-only: stats read once after the timed loop, then cleanup.
      const postLoopStats = addon ? parseStats(addon.stats()) : null;
      const cleanupStart = process.hrtime.bigint();
      kept.length = 0;
      await forceGc(4);
      if (addon) {
        for (let pass = 0; pass < 50; pass += 1) {
          const stats = parseStats(addon.stats());
          if (stats.live_bytes === 0 && stats.live_strings === 0) break;
          await forceGc(2);
        }
      }
      cleanupMs = Number(process.hrtime.bigint() - cleanupStart) / 1e6;
      const finalStats = addon ? parseStats(addon.stats()) : null;
      if (addon) {
        result.native_stats = {
          post_loop_live_bytes: postLoopStats.live_bytes,
          post_loop_live_strings: postLoopStats.live_strings,
          generated_during_turns: postLoopStats.total_generated - startStats.total_generated,
          generated_bytes_during_turns:
            postLoopStats.total_generated_bytes - startStats.total_generated_bytes,
          released_during_turns: postLoopStats.total_released - startStats.total_released,
          released_after_cleanup: finalStats.total_released - postLoopStats.total_released,
          final_live_bytes: finalStats.live_bytes,
          final_live_strings: finalStats.live_strings,
          final_total_generated: finalStats.total_generated,
          final_total_released: finalStats.total_released,
          copied_events: finalStats.copied_events,
          max_live_bytes: finalStats.max_live_bytes,
          stats_sampled_each_turn: false,
          note: 'stats read only after timed loop; no stats/smaps in timed loop',
        };
        result.finalization = {
          during_turns_count: result.native_stats.released_during_turns,
          during_turns_occurred: result.native_stats.released_during_turns > 0,
          after_cleanup_count: result.native_stats.released_after_cleanup,
          after_cleanup_occurred: result.native_stats.released_after_cleanup > 0,
        };
      }
      result.timing_scope =
        'timing-only: generation+viewport+content checks and configured yield only; no stats/smaps/forced GC in timed loop';
    }

    result.distinct_turn_markers = markers.size;
    result.output_bytes_total = outputBytes;
    result.content_ok = contentOk && viewportChecksum !== 0;
    result.elapsed_ms = {
      setup: Number(setupMs.toFixed(3)),
      turns: Number(turnsMs.toFixed(3)),
      cleanup_not_in_turns: Number(cleanupMs.toFixed(3)),
    };
    if (result.generation_error_events.length > 0) {
      throw new Error(
        `generation errors during turns: ${result.generation_error_events[0].name}: ${result.generation_error_events[0].message}`,
      );
    }
    if (!result.content_ok) throw new Error('content/viewport check failed');
    if (result.distinct_turn_markers !== config.turns) throw new Error('turn markers not unique');
    if (config.measurement === 'timing' && result.yield_awaits !== config.turns * result.yield_per_turn) {
      throw new Error('yield count mismatch');
    }
    result.ok = true;
    process.stdout.write(
      `${config.impl}/${config.yieldMode}/${config.measurement}: turns=${turnsMs.toFixed(1)}ms ` +
        `peakPSS=${peak ? peak.pss_kib : 'n/a'} nativePeak=${result.native_stats ? (result.native_stats.live_bytes_peak ?? result.native_stats.post_loop_live_bytes) : 'n/a'} ` +
        `capacityErrors=${result.capacity_errors_during_turns}\n`,
    );
  } catch (error) {
    exitCode = 1;
    result.error = {
      name: error && error.name,
      message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
    };
    process.stderr.write(`scenario FAILED: ${error && error.stack ? error.stack : error}\n`);
  }
  writeJsonIfRequested(process.argv, result);
  process.exitCode = exitCode;
}

main();
