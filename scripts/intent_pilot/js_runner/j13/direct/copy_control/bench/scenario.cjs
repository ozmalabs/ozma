'use strict';

const {
  loadCopyAddon,
  loadExternalAddon,
  parseStats,
  memorySample,
  makePeak,
  updatePeak,
  writeJsonIfRequested,
  forceGc,
  expectedLength,
  stockBufferReply,
} = require('../lib.cjs');

function argValue(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  if (index < 0) return fallback;
  const value = process.argv[index + 1];
  if (value === undefined) throw new Error(`missing value for --${name}`);
  return value;
}

const config = {
  impl: argValue('impl', 'copy'), // copy | external | stock
  retention: argValue('retention', 'bounded'), // bounded | retained
  measurement: argValue('measurement', 'timing'), // timing | memory
  turns: Number(argValue('turns', '650')),
  lines: Number(argValue('lines', '1000')),
  viewportUnits: Number(argValue('viewport-units', '1920')),
  boundedTurns: Number(argValue('bounded-turns', '8')),
};
if (!['copy', 'external', 'stock'].includes(config.impl)) throw new Error('bad impl');
if (!['bounded', 'retained'].includes(config.retention)) throw new Error('bad retention');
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
const retained = config.retention === 'retained';

function yieldImmediateOnce() {
  return new Promise((resolve) => setImmediate(resolve));
}

async function main() {
  const result = {
    suite: 'copy_control_scenario',
    impl: config.impl,
    retention: config.retention,
    measurement: config.measurement,
    turns: config.turns,
    lines: config.lines,
    bounded_turns: boundedTurns,
    ring_window: boundedTurns,
    viewport_units: config.viewportUnits,
    yield_mode: 'immediate',
    yield_per_turn: 1,
    yield_awaits: 0,
    forced_gc_during_turns: false,
    memory_sampling_in_loop: config.measurement === 'memory',
    ok: false,
    content_ok: false,
    distinct_turn_markers: 0,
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
    copy_accounting: null,
    external_accounting: null,
    finalization: null,
    error: null,
  };
  let exitCode = 0;
  try {
    const setupStart = process.hrtime.bigint();
    const copy = config.impl === 'copy' ? loadCopyAddon() : null;
    const external = config.impl === 'external' ? loadExternalAddon() : null;
    const addon = copy || external;
    let buffer = null;
    if (config.impl === 'stock') buffer = Buffer.allocUnsafe(65536);
    if (copy) {
      const caps = JSON.parse(copy.capabilities());
      if (
        caps.copy_api !== 'napi_create_string_latin1' ||
        caps.copied_into_v8 !== true ||
        caps.external_string !== false ||
        caps.file_backing !== false
      ) {
        throw new Error('unexpected copy capabilities');
      }
    }
    if (external) {
      const caps = JSON.parse(external.capabilities());
      if (!caps.external_string_latin1) throw new Error('unexpected external capabilities');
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

    const kept = retained ? new Array(config.turns) : new Array(boundedTurns);
    const markers = new Set();
    let contentOk = true;
    let viewportChecksum = 0;
    let outputBytes = 0;
    let livePeak = 0;
    let liveStringsPeak = 0;
    let liveBoxAfterCallMax = 0;
    let nonzeroLiveBoxSamples = 0;
    let nativeStatsEndOfTurns = null;
    let nativeStatsStartOfTurns = null;
    const turnsStart = process.hrtime.bigint();
    for (let turn = 0; turn < config.turns; turn += 1) {
      let value;
      try {
        if (config.impl === 'copy') value = copy.reply(turn, config.lines);
        else if (config.impl === 'external') value = external.reply(turn, config.lines);
        else value = stockBufferReply(turn, config.lines, buffer);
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
      if (retained) kept[turn] = value;
      else kept[turn % boundedTurns] = value;
      value = null;
      await yieldImmediateOnce();
      result.yield_awaits += 1;
      if (config.measurement === 'memory') {
        if (copy) {
          const stats = parseStats(copy.stats());
          if (stats.live_box_bytes > liveBoxAfterCallMax) liveBoxAfterCallMax = stats.live_box_bytes;
          if (stats.live_box_bytes !== 0 || stats.live_box_strings !== 0) nonzeroLiveBoxSamples += 1;
          if (stats.live_box_bytes > stats.max_live_bytes) contentOk = false;
          nativeStatsEndOfTurns = stats;
          if (!nativeStatsStartOfTurns) nativeStatsStartOfTurns = startStats;
        } else if (external) {
          const stats = parseStats(external.stats());
          if (stats.live_bytes > livePeak) livePeak = stats.live_bytes;
          if (stats.live_strings > liveStringsPeak) liveStringsPeak = stats.live_strings;
          if (stats.live_bytes > stats.max_live_bytes) contentOk = false;
          nativeStatsEndOfTurns = stats;
          if (!nativeStatsStartOfTurns) nativeStatsStartOfTurns = startStats;
        }
        const sample = memorySample();
        updatePeak(peak, sample);
        samples += 1;
      }
    }
    const turnsMs = Number(process.hrtime.bigint() - turnsStart) / 1e6;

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
      if (external) {
        for (let pass = 0; pass < 50; pass += 1) {
          const stats = parseStats(external.stats());
          if (stats.live_bytes === 0 && stats.live_strings === 0) break;
          await forceGc(2);
        }
      }
      cleanupMs = Number(process.hrtime.bigint() - cleanupStart) / 1e6;
      endAfterGc = memorySample();
      samples += 1;
      const after = addon ? parseStats(addon.stats()) : null;
      if (copy) {
        const statsEndOfTurns = nativeStatsEndOfTurns;
        const statsBeforeCleanup = beforeCleanup;
        const statsAfter = after;
        result.copy_accounting = {
          api: 'napi_create_string_latin1',
          external_string: false,
          file_backing: false,
          live_box_bytes_peak: statsEndOfTurns.peak_temp_box_bytes,
          peak_temp_box_bytes: statsEndOfTurns.peak_temp_box_bytes,
          live_box_bytes_after_call_max: liveBoxAfterCallMax,
          live_box_bytes_after_call_nonzero_samples: nonzeroLiveBoxSamples,
          box_released_before_return: liveBoxAfterCallMax === 0 && nonzeroLiveBoxSamples === 0,
          live_box_bytes_end_of_turns: statsEndOfTurns.live_box_bytes,
          live_box_bytes_at_end_before_cleanup: statsBeforeCleanup.live_box_bytes,
          live_box_bytes_final: statsAfter.live_box_bytes,
          live_box_strings_final: statsAfter.live_box_strings,
          total_box_bytes_generated: statsEndOfTurns.total_generated_bytes - startStats.total_generated_bytes,
          total_box_bytes_released: statsAfter.total_generated_bytes - startStats.total_generated_bytes,
          box_count_generated_during_turns: statsEndOfTurns.total_generated - startStats.total_generated,
          box_count_released_during_turns: statsEndOfTurns.total_released - startStats.total_released,
          box_count_released_after_turns_cleanup: statsAfter.total_released - statsEndOfTurns.total_released,
          copy_calls_during_turns: statsEndOfTurns.copy_calls - startStats.copy_calls,
          copied_bytes_into_v8_during_turns: statsEndOfTurns.total_copied_bytes - startStats.total_copied_bytes,
          copied_events: statsAfter.copied_events,
          stats_sampled_each_turn: true,
          release_checked_each_turn: true,
        };
        result.finalization = {
          box_generated_during_turns: statsEndOfTurns.total_generated - startStats.total_generated,
          box_released_during_turns: statsEndOfTurns.total_released - startStats.total_released,
          box_released_after_turns_cleanup: statsAfter.total_released - statsEndOfTurns.total_released,
          box_live_final: statsAfter.live_box_bytes,
        };
        if (statsAfter.live_box_bytes !== 0 || statsAfter.live_box_strings !== 0) {
          throw new Error('copy live Box bytes remain');
        }
        if (statsAfter.total_released !== statsAfter.total_generated) {
          throw new Error('copy Box release mismatch');
        }
        if (liveBoxAfterCallMax !== 0 || nonzeroLiveBoxSamples !== 0) {
          throw new Error('copy Box was live after a call');
        }
      } else if (external) {
        const statsEndOfTurns = nativeStatsEndOfTurns;
        const statsBeforeCleanup = beforeCleanup;
        const statsAfter = after;
        result.external_accounting = {
          live_bytes_peak: livePeak,
          live_strings_peak: liveStringsPeak,
          live_bytes_end_of_turns: statsEndOfTurns.live_bytes,
          live_strings_end_of_turns: statsEndOfTurns.live_strings,
          live_bytes_at_end_before_cleanup: statsBeforeCleanup.live_bytes,
          live_bytes_final: statsAfter.live_bytes,
          live_strings_final: statsAfter.live_strings,
          generated_during_turns: statsEndOfTurns.total_generated - startStats.total_generated,
          generated_bytes_during_turns:
            statsEndOfTurns.total_generated_bytes - startStats.total_generated_bytes,
          released_during_turns: statsEndOfTurns.total_released - startStats.total_released,
          released_after_turns_cleanup: statsAfter.total_released - statsEndOfTurns.total_released,
          copied_events: statsAfter.copied_events,
          stats_sampled_each_turn: true,
        };
        result.finalization = {
          during_turns_count: result.external_accounting.released_during_turns,
          during_turns_occurred: result.external_accounting.released_during_turns > 0,
          after_turns_count: result.external_accounting.released_after_turns_cleanup,
          after_turns_occurred: result.external_accounting.released_after_turns_cleanup > 0,
        };
        if (statsAfter.live_bytes !== 0 || statsAfter.live_strings !== 0) {
          throw new Error('external live bytes remain');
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
      const postLoopStats = addon ? parseStats(addon.stats()) : null;
      const cleanupStart = process.hrtime.bigint();
      kept.length = 0;
      await forceGc(4);
      if (external) {
        for (let pass = 0; pass < 50; pass += 1) {
          const stats = parseStats(external.stats());
          if (stats.live_bytes === 0 && stats.live_strings === 0) break;
          await forceGc(2);
        }
      }
      cleanupMs = Number(process.hrtime.bigint() - cleanupStart) / 1e6;
      const finalStats = addon ? parseStats(addon.stats()) : null;
      if (copy) {
        result.copy_accounting = {
          api: 'napi_create_string_latin1',
          external_string: false,
          file_backing: false,
          live_box_bytes_peak: postLoopStats.peak_temp_box_bytes,
          peak_temp_box_bytes: postLoopStats.peak_temp_box_bytes,
          live_box_bytes_after_call_max: null,
          live_box_bytes_after_call_nonzero_samples: null,
          box_released_before_return: postLoopStats.live_box_bytes === 0 && postLoopStats.total_released === postLoopStats.total_generated,
          live_box_bytes_post_loop: postLoopStats.live_box_bytes,
          live_box_bytes_final: finalStats.live_box_bytes,
          live_box_strings_final: finalStats.live_box_strings,
          total_box_bytes_generated: postLoopStats.total_generated_bytes - startStats.total_generated_bytes,
          total_box_bytes_released: finalStats.total_generated_bytes - startStats.total_generated_bytes,
          box_count_generated_during_turns: postLoopStats.total_generated - startStats.total_generated,
          box_count_released_during_turns: postLoopStats.total_released - startStats.total_released,
          box_count_released_after_cleanup: finalStats.total_released - postLoopStats.total_released,
          copy_calls_during_turns: postLoopStats.copy_calls - startStats.copy_calls,
          copied_bytes_into_v8_during_turns: postLoopStats.total_copied_bytes - startStats.total_copied_bytes,
          copied_events: finalStats.copied_events,
          stats_sampled_each_turn: false,
          note: 'stats read after timed loop; no stats/smaps/forced GC in timed loop',
        };
        result.finalization = {
          box_generated_during_turns: postLoopStats.total_generated - startStats.total_generated,
          box_released_during_turns: postLoopStats.total_released - startStats.total_released,
          box_released_after_cleanup: finalStats.total_released - postLoopStats.total_released,
          box_live_post_loop: postLoopStats.live_box_bytes,
          box_live_final: finalStats.live_box_bytes,
        };
        if (postLoopStats.live_box_bytes !== 0 || postLoopStats.live_box_strings !== 0) {
          throw new Error('copy Box remained live after timed loop');
        }
        if (finalStats.live_box_bytes !== 0 || finalStats.total_released !== finalStats.total_generated) {
          throw new Error('copy Box not released');
        }
      } else if (external) {
        result.external_accounting = {
          live_bytes_peak: null,
          live_strings_peak: null,
          live_bytes_end_of_turns: postLoopStats.live_bytes,
          live_strings_end_of_turns: postLoopStats.live_strings,
          live_bytes_post_loop: postLoopStats.live_bytes,
          live_bytes_final: finalStats.live_bytes,
          live_strings_final: finalStats.live_strings,
          generated_during_turns: postLoopStats.total_generated - startStats.total_generated,
          generated_bytes_during_turns:
            postLoopStats.total_generated_bytes - startStats.total_generated_bytes,
          released_during_turns: postLoopStats.total_released - startStats.total_released,
          released_after_cleanup: finalStats.total_released - postLoopStats.total_released,
          copied_events: finalStats.copied_events,
          stats_sampled_each_turn: false,
          note: 'stats read after timed loop; no stats/smaps/forced GC in timed loop',
        };
        result.finalization = {
          during_turns_count: result.external_accounting.released_during_turns,
          during_turns_occurred: result.external_accounting.released_during_turns > 0,
          after_cleanup_count: result.external_accounting.released_after_cleanup,
          after_cleanup_occurred: result.external_accounting.released_after_cleanup > 0,
        };
      }
      result.timing_scope =
        'timing-only: generation+viewport+content checks+one setImmediate yield per turn only; no stats/smaps/forced GC in timed loop';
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
    if (result.yield_awaits !== config.turns) throw new Error('yield count mismatch');
    result.ok = true;
    process.stdout.write(
      `${config.impl}/${config.retention}/${config.measurement}: turns=${turnsMs.toFixed(1)}ms ` +
        `peakPSS=${peak ? peak.pss_kib : 'n/a'} yield=${result.yield_awaits} ` +
        `capErr=${result.capacity_errors_during_turns}\n`,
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
