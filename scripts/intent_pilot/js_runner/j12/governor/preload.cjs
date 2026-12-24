'use strict';

// Opt-in preload for the native memory-saver governor.
// Load with: ozma-js --require /path/to/governor/preload.cjs ...
// The timer is unref'ed and samples at a low frequency. Only numeric counters
// are exposed or written; no heap objects, prompts or paths are reported.

const fs = require('node:fs');
const path = require('node:path');
const { isMainThread } = require('node:worker_threads');

const MiB = 1024 * 1024;

function envNumber(name, fallback, min, max) {
  const raw = process.env[name];
  if (raw === undefined || raw === '') {
    return fallback;
  }
  const value = Number(raw);
  if (!Number.isFinite(value) || value < min || value > max) {
    return fallback;
  }
  return value;
}

const config = {
  highBytes: Math.floor(
    envNumber('OZMA_GOVERNOR_HIGH_MIB', 560, 1, 100000) * MiB,
  ),
  lowBytes: Math.floor(
    envNumber('OZMA_GOVERNOR_LOW_MIB', 460, 0, 99999) * MiB,
  ),
  maxDutyMs: Math.floor(
    envNumber('OZMA_GOVERNOR_MAX_DUTY_MS', 4000, 1, 3600000),
  ),
  cooldownMs: Math.floor(
    envNumber('OZMA_GOVERNOR_COOLDOWN_MS', 15000, 0, 3600000),
  ),
  intervalMs: Math.floor(
    envNumber('OZMA_GOVERNOR_INTERVAL_MS', 250, 10, 60000),
  ),
};

const counters = {
  pid: process.pid,
  ppid: process.ppid,
  main_thread: isMainThread ? 1 : 0,
  worker_thread: isMainThread ? 0 : 1,
  addon_loaded: 0,
  init_status: 0,
  unsupported_engine: 0,
  load_error: 0,
  init_error: 0,
  sample_errors: 0,
  timer_unref: 0,
};

let addon = null;
let timer = null;
let shutdownDone = false;

if (!isMainThread) {
  // Worker threads have their own isolate. Never touch the main app isolate
  // or start a timer from a worker preload.
} else {
  try {
    const addonPath = path.join(__dirname, 'build', 'ozma_governor.node');
    addon = require(addonPath);
    counters.addon_loaded = 1;
    const status = addon.init({
      isMainThread: true,
      highBytes: config.highBytes,
      lowBytes: config.lowBytes,
      maxDutyMs: config.maxDutyMs,
      cooldownMs: config.cooldownMs,
      intervalMs: config.intervalMs,
    });
    counters.init_status = typeof status === 'number' ? status : -1;
    if (counters.init_status !== 1) {
      counters.init_error = 1;
      addon = null;
    }
  } catch (error) {
    addon = null;
    counters.addon_loaded = 0;
    const message =
      error && typeof error.message === 'string' ? error.message : '';
    if (
      message.includes('undefined symbol') ||
      message.includes('SetMemorySaverMode')
    ) {
      counters.unsupported_engine = 1;
    } else {
      counters.load_error = 1;
    }
  }
}

function tick() {
  if (!addon) {
    return;
  }
  try {
    const usage = process.memoryUsage();
    addon.sample(
      Date.now(),
      usage.heapUsed,
      usage.heapTotal,
      usage.external,
      usage.rss,
    );
  } catch (_error) {
    counters.sample_errors += 1;
    stopTimer();
    try {
      addon.disable(Date.now(), 0);
    } catch (_ignored) {
      // Keep exit cleanup as the final fallback.
    }
  }
}

function stopTimer() {
  if (timer !== null) {
    clearInterval(timer);
    timer = null;
  }
}

function shutdown(exiting) {
  stopTimer();
  if (!addon || shutdownDone) {
    return 0;
  }
  shutdownDone = true;
  try {
    return addon.disable(Date.now(), exiting ? 1 : 0);
  } catch (_error) {
    counters.sample_errors += 1;
    return 0;
  }
}

function stats() {
  let native = {};
  if (addon) {
    try {
      native = addon.stats();
    } catch (_error) {
      counters.sample_errors += 1;
    }
  }
  return Object.assign({}, counters, native);
}

function statsPath() {
  const explicit = process.env.OZMA_GOVERNOR_STATS_FILE;
  if (explicit) {
    return { file: explicit, dir: null };
  }
  const directory = process.env.OZMA_GOVERNOR_STATS_DIR;
  if (directory) {
    return {
      file: path.join(directory, `governor-${process.pid}.json`),
      dir: directory,
    };
  }
  return null;
}

function writeStats() {
  const target = statsPath();
  if (!target) {
    return;
  }
  try {
    if (target.dir) {
      fs.mkdirSync(target.dir, { recursive: true });
    }
    const body = `${JSON.stringify(stats())}\n`;
    const temp = `${target.file}.tmp`;
    fs.writeFileSync(temp, body);
    fs.renameSync(temp, target.file);
  } catch (_error) {
    // Statistics are best-effort diagnostics; never disturb the application.
  }
}

if (isMainThread) {
  if (addon) {
    timer = setInterval(tick, config.intervalMs);
    if (timer && typeof timer.unref === 'function') {
      timer.unref();
      counters.timer_unref = 1;
    }
  }
  process.on('exit', () => {
    shutdown(true);
    writeStats();
  });
}

module.exports = {
  stats,
  disable: () => shutdown(false),
};
