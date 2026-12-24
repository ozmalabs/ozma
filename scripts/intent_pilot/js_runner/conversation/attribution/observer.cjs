'use strict';

// Separate diagnostic preload. Load this file BEFORE dispatch/preload.cjs:
//   ozma-js --require observer.cjs --require ../dispatch/preload.cjs ENTRY ...
//
// It is inert unless OZMA_JS_STATS=1 and OZMA_JS_ATTRIBUTION=1 are both set
// (the same condition that makes dispatch/preload.cjs sample call sites).
// When active it wraps node:util.getCallSites so each existing dispatch
// attribution sample is also classified by the immediate path caller:
//   - the canonical entry script index.js
//   - the sibling app.js
//   - other (helper/internal/unknown callers are sanitized into counts)
//
// The wrapper calls the original getCallSites exactly once per observed call,
// requesting one extra frame to remove its own frame and preserve the frame
// numbering seen by dispatch/preload.cjs. No stack, frame or path is retained
// per call; only integer counters are kept and printed once at normal exit as
//   OZMA_JS_OBSERVER_STATS {"...":n,...}

const { isMainThread } = require('node:worker_threads');

function activate() {
  if (!isMainThread) return;
  if (process.env.OZMA_JS_STATS !== '1') return;
  if (process.env.OZMA_JS_ATTRIBUTION !== '1') return;

  const util = require('node:util');
  const originalGetCallSites = util.getCallSites;
  if (typeof originalGetCallSites !== 'function') return;

  const entryPath = process.argv[1];
  if (typeof entryPath !== 'string' || entryPath.length === 0) return;
  if (entryPath.charAt(0) !== '/') return;

  const lastSlash = entryPath.lastIndexOf('/');
  const entryBase = lastSlash >= 0 ? entryPath.slice(lastSlash + 1) : entryPath;
  const indexPath = ['index.js', 'npm-loader.js'].includes(entryBase)
    ? entryPath.slice(0, lastSlash + 1) + 'index.js' : null;
  const appPath =
    lastSlash >= 0 ? entryPath.slice(0, lastSlash + 1) + 'app.js' : null;

  let pathToFileURL = null;
  try {
    pathToFileURL = require('node:url').pathToFileURL;
  } catch {
    pathToFileURL = null;
  }
  let indexUrl = null;
  let appUrl = null;
  if (typeof pathToFileURL === 'function') {
    try {
      if (indexPath !== null) indexUrl = pathToFileURL(indexPath).href;
    } catch {
      indexUrl = null;
    }
    try {
      if (appPath !== null) appUrl = pathToFileURL(appPath).href;
    } catch {
      appUrl = null;
    }
  }

  // Identify the dispatch preload from process.execArgv so an unrelated caller
  // of util.getCallSites is not mistaken for a path-wrapper probe. With no
  // verified preload, leave the diagnostic inactive.
  const dispatchNames = new Set();
  try {
    const fs = require('node:fs');
    const selfReal = (() => {
      try {
        return fs.realpathSync(__filename);
      } catch {
        return __filename;
      }
    })();
    const execArgv = Array.isArray(process.execArgv) ? process.execArgv : [];
    const candidates = [];
    for (let i = 0; i < execArgv.length; i += 1) {
      const arg = execArgv[i];
      if (arg === '--require' || arg === '-r') {
        if (i + 1 < execArgv.length) candidates.push(execArgv[i + 1]);
      } else if (
        typeof arg === 'string' &&
        arg.startsWith('--require=')
      ) {
        candidates.push(arg.slice('--require='.length));
      }
      void arg;
    }
    for (const candidate of candidates) {
      if (typeof candidate !== 'string' || candidate.length === 0) continue;
      let real = candidate;
      try {
        real = fs.realpathSync(candidate);
      } catch {
        real = candidate;
      }
      if (real === selfReal || !real.endsWith('/dispatch/preload.cjs')) continue;
      dispatchNames.add(real);
      dispatchNames.add(candidate);
      if (typeof pathToFileURL === 'function') {
        try {
          dispatchNames.add(pathToFileURL(real).href);
        } catch {
          // Ignore malformed/non-path preload names.
        }
      }
    }
  } catch {
    dispatchNames.clear();
  }

  if (dispatchNames.size === 0) return;

  const counts = {
    observed_get_call_sites_calls: 0,
    dispatch_probe_calls: 0,
    non_dispatch_get_call_sites_calls: 0,
    immediate_index_js_calls: 0,
    immediate_app_js_calls: 0,
    immediate_other_calls: 0,
    immediate_unknown_calls: 0,
  };

  function classifyImmediate(scriptName) {
    if (typeof scriptName !== 'string' || scriptName.length === 0) {
      counts.immediate_unknown_calls += 1;
      return;
    }
    if (
      indexPath !== null &&
      (scriptName === indexPath || (indexUrl !== null && scriptName === indexUrl))
    ) {
      counts.immediate_index_js_calls += 1;
      return;
    }
    if (
      appPath !== null &&
      (scriptName === appPath || (appUrl !== null && scriptName === appUrl))
    ) {
      counts.immediate_app_js_calls += 1;
      return;
    }
    counts.immediate_other_calls += 1;
  }

  // Method/default signature keeps function.length === 0 like the original.
  function getCallSites(frameCount = 10, options) {
    const argc = arguments.length;
    let args = null;
    let shifted = false;

    if (argc === 0) {
      args = [11];
      shifted = true;
    } else if (argc === 1) {
      if (frameCount === undefined) {
        args = [11];
        shifted = true;
      } else if (
        typeof frameCount === 'number' &&
        frameCount >= 1 &&
        frameCount < 200
      ) {
        args = [frameCount + 1];
        shifted = true;
      } else if (
        frameCount !== null &&
        typeof frameCount === 'object'
      ) {
        args = [11, frameCount];
        shifted = true;
      }
    } else {
      if (frameCount === undefined) {
        args = [11, options];
        shifted = true;
      } else if (
        typeof frameCount === 'number' &&
        frameCount >= 1 &&
        frameCount < 200
      ) {
        args = Array.prototype.slice.call(arguments);
        args[0] = frameCount + 1;
        shifted = true;
      }
    }

    const raw = shifted
      ? originalGetCallSites.apply(this, args)
      : originalGetCallSites.apply(this, arguments);

    if (!shifted) return raw;

    counts.observed_get_call_sites_calls += 1;
    const probeCaller =
      raw.length > 1 && raw[1] !== undefined ? raw[1].scriptName : undefined;
    const isDispatchProbe =
      (typeof probeCaller === 'string' && dispatchNames.has(probeCaller));
    if (isDispatchProbe) {
      counts.dispatch_probe_calls += 1;
      const immediate =
        raw.length > 2 && raw[2] !== undefined ? raw[2].scriptName : undefined;
      classifyImmediate(immediate);
    } else {
      counts.non_dispatch_get_call_sites_calls += 1;
    }

    // Drop only our own frame so callers see the same frame indices as before.
    return raw.slice(1);
  }

  util.getCallSites = getCallSites;

  process.on('exit', () => {
    const payload = {
      observed_get_call_sites_calls: counts.observed_get_call_sites_calls,
      dispatch_probe_calls: counts.dispatch_probe_calls,
      non_dispatch_get_call_sites_calls:
        counts.non_dispatch_get_call_sites_calls,
      immediate_index_js_calls: counts.immediate_index_js_calls,
      immediate_app_js_calls: counts.immediate_app_js_calls,
      immediate_other_calls: counts.immediate_other_calls,
      immediate_unknown_calls: counts.immediate_unknown_calls,
    };
    try {
      const fs = require('node:fs');
      fs.writeSync(
        2,
        `OZMA_JS_OBSERVER_STATS ${JSON.stringify(payload)}\n`
      );
    } catch {
      // Keep process exit behavior authoritative if stderr is closed.
    }
  });
}

activate();
