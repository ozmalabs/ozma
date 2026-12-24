'use strict';

// J12 boundaries placement diagnostic/experiment preload.
//
// Opt-in and app-child-only: completely inert unless all explicit gates hold:
//   OZMA_J12_PLACEMENT=1
//   COPILOT_RUN_APP=1                 (actual app child, not loader parent)
//   OZMA_J12_PLACEMENT_FIXTURE_ONLY=1  (explicit synthetic fixture-only gate)
//   OZMA_J12_PLACEMENT_MODE=count-only|native
//   native mode also needs OZMA_J12_PLACEMENT_ADDON set to an absolute path.
//
// Post-result substitution of Array.prototype.join:
//   - the exact original join is invoked once via captured Reflect.apply with
//     the exact receiver and arguments, outside any catch; original exceptions
//     propagate unchanged and original return values/identity are preserved;
//   - the receiver and arguments are never inspected after/before the call;
//     getters/proxies are never re-invoked by this file;
//   - only a primitive string result is considered, gated to 16,384..1,000,000
//     UTF-16 code units, containing the owned synthetic code marker and ANSI
//     formatting; reason only touches the returned primitive string;
//   - in native mode nativeAddon.fromString(result) is called with only that
//     primitive string; the returned value is used only if it is strictly
//     equal (===) to the original result, otherwise the original result is
//     returned and a miss is counted;
//   - all post-result work runs under a reentrancy guard; no content, arguments,
//     receiver data, paths, or addon error messages are retained or written.
//
// The addon path is not inspected, hashed, waited for, or written to any
// report. Loading is fail-closed: a missing/relative/invalid addon leaves
// results unchanged and is recorded only as boolean flags and counters.

(function activate() {
  try {
    const { isMainThread } = require('node:worker_threads');
    if (!isMainThread) return;
  } catch {
    return;
  }
  if (process.env.OZMA_J12_PLACEMENT !== '1') return;
  if (process.env.COPILOT_RUN_APP !== '1') return;
  if (process.env.OZMA_J12_PLACEMENT_FIXTURE_ONLY !== '1') return;
  const MODE = process.env.OZMA_J12_PLACEMENT_MODE;
  if (MODE !== 'count-only' && MODE !== 'native') return;

  const fs = require('node:fs');
  const path = require('node:path');

  const MIN_UNITS = 16 * 1024;
  const MAX_UNITS = 1_000_000;
  const CODE_MARKER = 'const record_';
  const ANSI_FORMATTING = /\u001b\[[0-9;?]*[A-Za-z]/;
  const OUT_PATH = process.env.OZMA_J12_PLACEMENT_OUT || '';

  const reflectApply = Reflect.apply;
  const defineProperty = Object.defineProperty;
  const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  const jsonStringify = JSON.stringify;
  const jsonParse = JSON.parse;
  const writeFileSync = fs.writeFileSync;
  const hasOwn = Object.prototype.hasOwnProperty;

  const GLOBAL_STATS_KEYS = [
    'open_handles',
    'live_backings',
    'mapped_bytes',
    'total_backings',
    'unmapped_backings',
    'sealed_copy_bytes',
    'strings',
    'external',
    'finalized',
    'live_external',
    'from_string_calls',
    'from_string_external',
    'from_string_fallbacks_capacity',
    'from_string_fallbacks_error',
    'from_string_empty',
    'from_string_copied_bytes',
  ];

  function readGlobalStats(target) {
    if (
      !target ||
      (typeof target !== 'object' && typeof target !== 'function') ||
      typeof target.global_stats !== 'function'
    ) {
      return null;
    }
    try {
      const raw = target.global_stats();
      if (typeof raw !== 'string') return null;
      const parsed = jsonParse(raw);
      if (parsed === null || typeof parsed !== 'object') return null;
      const selected = {};
      for (let i = 0; i < GLOBAL_STATS_KEYS.length; i += 1) {
        const key = GLOBAL_STATS_KEYS[i];
        const value = parsed[key];
        selected[key] =
          typeof value === 'number' && Number.isFinite(value) ? value : 0;
      }
      return selected;
    } catch {
      return null;
    }
  }

  const addonConfigured =
    typeof process.env.OZMA_J12_PLACEMENT_ADDON === 'string' &&
    process.env.OZMA_J12_PLACEMENT_ADDON.length > 0;
  const addonAbsolute =
    addonConfigured && path.isAbsolute(process.env.OZMA_J12_PLACEMENT_ADDON);
  let addon = null;
  let addonLoaded = false;
  let addonLoadError = false;
  if (MODE === 'native') {
    if (!addonConfigured || !addonAbsolute) {
      addonLoadError = true;
    } else {
      try {
        addon = require(process.env.OZMA_J12_PLACEMENT_ADDON);
        addonLoaded = true;
      } catch {
        addonLoadError = true;
        addon = null;
      }
    }
  }
  const addonHasFromString =
    addonLoaded &&
    addon !== null &&
    (typeof addon === 'object' || typeof addon === 'function') &&
    typeof addon.fromString === 'function';
  const addonHasGlobalStats =
    addonLoaded &&
    addon !== null &&
    (typeof addon === 'object' || typeof addon === 'function') &&
    typeof addon.global_stats === 'function';
  const globalStatsBefore = addonHasGlobalStats
    ? readGlobalStats(addon)
    : null;

  const stats = {
    observed_join_calls: 0,
    non_string_results: 0,
    below_min: 0,
    above_max: 0,
    in_range: 0,
    missing_code_marker: 0,
    missing_ansi: 0,
    eligible_outputs: 0,
    addon_attempts: 0,
    returned_equal: 0,
    misses: 0,
    addon_errors: 0,
    addon_unavailable: 0,
    reentrant_skipped: 0,
    postprocess_errors: 0,
    native_backed_confirmed: 0,
    capacity_fallbacks_confirmed: 0,
    error_fallbacks_confirmed: 0,
    empty_fallbacks_confirmed: 0,
    unclassified_addon_calls: 0,
  };
  let busy = false;

  function processResult(originalResult) {
    if (typeof originalResult !== 'string') {
      stats.observed_join_calls += 1;
      stats.non_string_results += 1;
      return originalResult;
    }
    stats.observed_join_calls += 1;
    const length = originalResult.length;
    if (length < MIN_UNITS) {
      stats.below_min += 1;
      return originalResult;
    }
    if (length > MAX_UNITS) {
      stats.above_max += 1;
      return originalResult;
    }
    stats.in_range += 1;
    if (originalResult.indexOf(CODE_MARKER) === -1) {
      stats.missing_code_marker += 1;
      return originalResult;
    }
    if (!ANSI_FORMATTING.test(originalResult)) {
      stats.missing_ansi += 1;
      return originalResult;
    }
    stats.eligible_outputs += 1;
    if (MODE !== 'native') return originalResult;
    if (!addonHasFromString) {
      stats.addon_unavailable += 1;
      return originalResult;
    }
    stats.addon_attempts += 1;
    const before = addonHasGlobalStats ? readGlobalStats(addon) : null;
    let replacement;
    let threw = false;
    try {
      replacement = addon.fromString(originalResult);
    } catch {
      threw = true;
    }
    const after = addonHasGlobalStats ? readGlobalStats(addon) : null;
    if (threw) {
      stats.addon_errors += 1;
      return originalResult;
    }
    let backed = false;
    let capacity = false;
    let errorFallback = false;
    let emptyFallback = false;
    if (before !== null && after !== null) {
      backed =
        (after.from_string_external || 0) -
          (before.from_string_external || 0) >
        0;
      capacity =
        (after.from_string_fallbacks_capacity || 0) -
          (before.from_string_fallbacks_capacity || 0) >
        0;
      errorFallback =
        (after.from_string_fallbacks_error || 0) -
          (before.from_string_fallbacks_error || 0) >
        0;
      emptyFallback =
        (after.from_string_empty || 0) - (before.from_string_empty || 0) >
        0;
      if (backed) stats.native_backed_confirmed += 1;
      if (capacity) stats.capacity_fallbacks_confirmed += 1;
      if (errorFallback) stats.error_fallbacks_confirmed += 1;
      if (emptyFallback) stats.empty_fallbacks_confirmed += 1;
      if (!backed && !capacity && !errorFallback && !emptyFallback) {
        stats.unclassified_addon_calls += 1;
      }
    } else {
      stats.unclassified_addon_calls += 1;
    }
    if (replacement === originalResult) {
      stats.returned_equal += 1;
      return replacement;
    }
    stats.misses += 1;
    return originalResult;
  }

  const target = Array.prototype;
  const descriptor = getOwnPropertyDescriptor(target, 'join');
  if (
    !descriptor ||
    !hasOwn.call(descriptor, 'value') ||
    descriptor.configurable === false ||
    descriptor.writable === false ||
    typeof descriptor.value !== 'function'
  ) {
    return;
  }
  const originalJoin = descriptor.value;

  // Concise method: non-constructible, no own prototype, dynamic this/arguments.
  const wrapper = {
    join() {
      // Exact original invocation once; deliberately outside any try/catch so
      // original exceptions propagate unchanged. Receiver/arguments are only
      // forwarded, never inspected.
      const originalResult = reflectApply(originalJoin, this, arguments);
      if (busy) {
        stats.reentrant_skipped += 1;
        return originalResult;
      }
      busy = true;
      try {
        try {
          return processResult(originalResult);
        } catch {
          stats.postprocess_errors += 1;
          return originalResult;
        }
      } finally {
        busy = false;
      }
    },
  }.join;

  try {
    defineProperty(wrapper, 'name', {
      value: originalJoin.name,
      configurable: true,
    });
  } catch {
    // Not behaviorally relevant for join calls.
  }
  try {
    defineProperty(wrapper, 'length', {
      value: originalJoin.length,
      configurable: true,
    });
  } catch {
    // Not behaviorally relevant for join calls.
  }
  defineProperty(target, 'join', {
    value: wrapper,
    writable: descriptor.writable,
    enumerable: descriptor.enumerable,
    configurable: descriptor.configurable,
  });

  process.on('exit', function () {
    try {
      if (!OUT_PATH) return;
      busy = true;
      try {
        const globalStatsAfter = addonHasGlobalStats
          ? readGlobalStats(addon)
          : null;
        let globalStatsDelta = null;
        if (globalStatsBefore !== null && globalStatsAfter !== null) {
          globalStatsDelta = {};
          for (let i = 0; i < GLOBAL_STATS_KEYS.length; i += 1) {
            const key = GLOBAL_STATS_KEYS[i];
            globalStatsDelta[key] =
              globalStatsAfter[key] - globalStatsBefore[key];
          }
        }
        const report = {
          schema: 'ozma-j12-boundaries-placement-preload-v1',
          task: 'J12 boundaries placement post-result Array.join substitution',
          enabled: true,
          app_child_detected: true,
          fixture_only_env: true,
          mode: MODE,
          addon: {
            configured: addonConfigured,
            absolute: addonAbsolute,
            loaded: addonLoaded,
            has_from_string: addonHasFromString,
            has_global_stats: addonHasGlobalStats,
            load_error: addonLoadError,
            global_stats_before: globalStatsBefore,
            global_stats_after: globalStatsAfter,
            global_stats_delta: globalStatsDelta,
          },
          gate: {
            min_utf16_units: MIN_UNITS,
            max_utf16_units: MAX_UNITS,
            requires_synthetic_code_marker: true,
            requires_ansi_formatting: true,
            code_marker_length: CODE_MARKER.length,
          },
          stats: stats,
          integrity: {
            content_retained: false,
            arguments_retained: false,
            receiver_inspected: false,
            getters_or_proxies_reinvoked: false,
            original_invoked_once_per_call: true,
            errors_propagated_unchanged: true,
          },
        };
        writeFileSync(OUT_PATH, jsonStringify(report) + '\n', {
          encoding: 'utf8',
        });
      } finally {
        busy = false;
      }
    } catch {
      // Never interfere with application exit.
    }
  });
})();
