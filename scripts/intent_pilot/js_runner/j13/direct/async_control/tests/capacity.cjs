'use strict';

const { loadAddon, parseStats, writeJsonIfRequested, forceGc } = require('../lib.cjs');

const addon = loadAddon();
const results = {
  suite: 'async_control_capacity',
  ok: false,
  fallback_behavior: 'none; RangeError without creating/charging a reply',
  max_live_bytes: null,
  live_bytes_at_cap: null,
  live_strings_at_cap: null,
  generated_replies_at_cap: null,
  capacity_error_name: null,
  error_message_contains_limit: false,
  second_call_also_rejected: false,
  errors_during_probe: 0,
  final_live_bytes: null,
  final_live_strings: null,
  total_generated: null,
  total_released: null,
  error: null,
};

function fill() {
  const held = [];
  let error = null;
  let generated = 0;
  let bytes = 0;
  for (let index = 0; index < 5000; index += 1) {
    try {
      const reply = addon.reply(index % 10000, 1000);
      held.push(reply);
      generated += 1;
      bytes += reply.length;
    } catch (caught) {
      error = caught;
      break;
    }
  }
  return { held, error, generated, bytes };
}

(async () => {
  let exitCode = 0;
  try {
    const before = parseStats(addon.stats());
    let cap = fill();
    if (!(cap.error instanceof RangeError)) throw new Error('capacity did not throw RangeError');
    results.capacity_error_name = cap.error.name;
    results.error_message_contains_limit = /limit|cap/i.test(cap.error.message);
    if (!results.error_message_contains_limit) throw new Error('capacity message missing limit');
    const atCap = parseStats(addon.stats());
    results.max_live_bytes = atCap.max_live_bytes;
    results.live_bytes_at_cap = atCap.live_bytes;
    results.live_strings_at_cap = atCap.live_strings;
    results.generated_replies_at_cap = cap.generated;
    if (atCap.live_bytes > atCap.max_live_bytes) throw new Error('cap exceeded');
    if (atCap.live_bytes !== cap.bytes) throw new Error('live bytes mismatch');
    if (atCap.live_strings !== cap.generated) throw new Error('live strings mismatch');
    if (atCap.total_generated !== before.total_generated + cap.generated) {
      throw new Error('generated count mismatch');
    }
    results.errors_during_probe += 1;
    let secondError = null;
    try {
      addon.reply(0, 1000);
    } catch (caught) {
      secondError = caught;
    }
    results.second_call_also_rejected = secondError instanceof RangeError;
    if (!results.second_call_also_rejected) throw new Error('second over-cap call did not reject');
    const afterSecond = parseStats(addon.stats());
    if (
      afterSecond.live_bytes !== atCap.live_bytes ||
      afterSecond.live_strings !== atCap.live_strings ||
      afterSecond.total_generated !== atCap.total_generated
    ) {
      throw new Error('failed over-cap call mutated counters');
    }
    cap.held = null;
    cap = null;
    for (let attempt = 0; attempt < 80; attempt += 1) {
      await forceGc(2);
      const stats = parseStats(addon.stats());
      if (stats.live_bytes === 0 && stats.live_strings === 0) break;
    }
    const finalStats = parseStats(addon.stats());
    results.final_live_bytes = finalStats.live_bytes;
    results.final_live_strings = finalStats.live_strings;
    results.total_generated = finalStats.total_generated;
    results.total_released = finalStats.total_released;
    if (finalStats.live_bytes !== 0 || finalStats.live_strings !== 0) {
      throw new Error('capacity probe did not release all backing');
    }
    if (finalStats.total_released !== finalStats.total_generated) {
      throw new Error('capacity probe release mismatch');
    }
    results.ok = true;
    process.stdout.write(
      `capacity ok: ${results.live_bytes_at_cap}/${results.max_live_bytes} B, ` +
        `RangeError, no fallback, final live 0\n`,
    );
  } catch (error) {
    exitCode = 1;
    results.error = {
      name: error && error.name,
      message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
    };
    process.stderr.write(`capacity FAILED: ${error && error.stack ? error.stack : error}\n`);
  }
  writeJsonIfRequested(process.argv, results);
  process.exitCode = exitCode;
})();
