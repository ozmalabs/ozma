'use strict';

// Opt-in runner preload for the narrow POSIX path.basename/dirname experiment.
// Activation requires the main thread, the selector-set dispatch marker, a
// canonical absolute pinned entry matching process.argv[1], and an absolute
// .so addon path. Any failed check leaves the built-in path untouched.
//
// Dispatch policies:
//   basename-v1  -> adapts path.basename only
//   posix-path-v1 -> adapts path.basename and path.dirname

const { isMainThread } = require('node:worker_threads');

function canonicalAbsoluteEntry(value) {
  if (typeof value !== 'string' || value.length === 0) return false;
  const path = require('node:path');
  const fs = require('node:fs');
  if (!path.isAbsolute(value)) return false;
  try {
    return fs.realpathSync(value) === value;
  } catch {
    return false;
  }
}

function validAddonPath(value) {
  if (typeof value !== 'string' || !value.endsWith('.so')) return false;
  const path = require('node:path');
  const fs = require('node:fs');
  if (!path.isAbsolute(value)) return false;
  try {
    return fs.statSync(value).isFile();
  } catch {
    return false;
  }
}

function activate() {
  if (!isMainThread) return;

  const entryPath = process.env.OZMA_JS_ENTRY;
  const dispatch = process.env.OZMA_JS_DISPATCH;
  const addonPath = process.env.OZMA_JS_ADDON;
  const basenameEnabled =
    dispatch === 'basename-v1' || dispatch === 'posix-path-v1';
  const dirnameEnabled = dispatch === 'posix-path-v1';
  if (!basenameEnabled && !dirnameEnabled) return;
  if (!canonicalAbsoluteEntry(entryPath)) return;
  if (process.argv[1] !== entryPath) return;
  if (!validAddonPath(addonPath)) return;

  const path = require('node:path');
  const fs = require('node:fs');
  const { syncBuiltinESMExports } = require('node:module');

  const addonModule = { exports: {} };
  try {
    process.dlopen(addonModule, addonPath);
  } catch {
    return;
  }
  const addon = addonModule.exports;
  if (
    addon === null ||
    typeof addon !== 'object' ||
    typeof addon.basename !== 'function' ||
    typeof addon.dirname !== 'function' ||
    typeof addon.getStats !== 'function'
  ) {
    return;
  }

  const statsEnabled = process.env.OZMA_JS_STATS === '1';
  const attributionEnabled =
    statsEnabled && process.env.OZMA_JS_ATTRIBUTION === '1';

  let entryUrl = null;
  let getCallSites = null;
  if (attributionEnabled) {
    try {
      const { pathToFileURL } = require('node:url');
      entryUrl = pathToFileURL(entryPath).href;
      const util = require('node:util');
      if (typeof util.getCallSites === 'function') {
        getCallSites = util.getCallSites;
      }
    } catch {
      getCallSites = null;
    }
  }

  const state = {
    addon,
    attribution: attributionEnabled,
    entryPath,
    entryUrl,
    getCallSites,
    fallbackCalls: 0,
    directEntryCalls: 0,
    directBasenameCalls: 0,
    directDirnameCalls: 0,
  };

  const { basename: nativeBasename, dirname: nativeDirname } = addon;
  const MAX_PATH_UNITS = 4096;

  function makeBasenameWrapper(original) {
    // Method shorthand is non-constructible like the original built-in and
    // has length 2, matching path.basename(path, suffix).
    return {
      basename(pathArg, suffix) {
        void suffix;
        if (
          arguments.length === 1 &&
          typeof pathArg === 'string' &&
          pathArg.length <= MAX_PATH_UNITS
        ) {
          const result = nativeBasename(pathArg);
          if (state.attribution) {
            let sites = null;
            if (state.getCallSites !== null) {
              try {
                // Frame 0 is this wrapper; frame 1 is the immediate caller.
                sites = state.getCallSites(2);
              } catch {
                sites = null;
              }
            }
            if (sites !== null && sites.length > 1) {
              const frame = sites[1];
              const scriptName = frame === undefined ? undefined : frame.scriptName;
              if (
                scriptName === state.entryPath ||
                (state.entryUrl !== null && scriptName === state.entryUrl)
              ) {
                state.directEntryCalls += 1;
                state.directBasenameCalls += 1;
              }
            }
          }
          return result;
        }
        state.fallbackCalls += 1;
        return original.apply(this, arguments);
      },
    }.basename;
  }

  function makeDirnameWrapper(original) {
    // Method shorthand is non-constructible and has length 1 like the
    // original path.dirname(path).
    return {
      dirname(pathArg) {
        if (
          arguments.length === 1 &&
          typeof pathArg === 'string' &&
          pathArg.length <= MAX_PATH_UNITS
        ) {
          const result = nativeDirname(pathArg);
          if (state.attribution) {
            let sites = null;
            if (state.getCallSites !== null) {
              try {
                // Frame 0 is this wrapper; frame 1 is the immediate caller.
                sites = state.getCallSites(2);
              } catch {
                sites = null;
              }
            }
            if (sites !== null && sites.length > 1) {
              const frame = sites[1];
              const scriptName = frame === undefined ? undefined : frame.scriptName;
              if (
                scriptName === state.entryPath ||
                (state.entryUrl !== null && scriptName === state.entryUrl)
              ) {
                state.directEntryCalls += 1;
                state.directDirnameCalls += 1;
              }
            }
          }
          return result;
        }
        state.fallbackCalls += 1;
        return original.apply(this, arguments);
      },
    }.dirname;
  }

  function install(property, makeWrapper) {
    const original = path[property];
    path[property] = makeWrapper(original);
    if (path.posix && path.posix !== path) {
      const originalPosix = path.posix[property];
      path.posix[property] = makeWrapper(originalPosix);
    }
  }

  if (basenameEnabled) install('basename', makeBasenameWrapper);
  if (dirnameEnabled) install('dirname', makeDirnameWrapper);

  // Propagate the process-wide binding to ESM named/default built-in exports.
  syncBuiltinESMExports();

  if (statsEnabled) {
    process.on('exit', () => {
      let nativeStats;
      try {
        nativeStats = state.addon.getStats();
      } catch {
        return;
      }
      const payload = {
        native_calls: Number(nativeStats.native_calls),
        fallback_calls: state.fallbackCalls,
        peak_scratch_bytes: Number(nativeStats.peak_scratch_bytes),
      };
      if (state.attribution) {
        payload.direct_entry_calls = state.directEntryCalls;
        payload.direct_dirname_calls = state.directDirnameCalls;
        payload.direct_basename_calls = state.directBasenameCalls;
      }
      try {
        fs.writeSync(2, `OZMA_JS_STATS ${JSON.stringify(payload)}\n`);
      } catch {
        // Keep process exit behavior authoritative if stderr is closed.
      }
    });
  }
}

activate();
