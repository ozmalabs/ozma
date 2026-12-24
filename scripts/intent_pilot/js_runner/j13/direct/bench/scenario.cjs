'use strict';

const {
  loadAddon,
  parseStats,
  memorySample,
  writeJsonIfRequested,
  forceGc,
} = require('../tests/common.cjs');

function argValue(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  if (index < 0) return fallback;
  const value = process.argv[index + 1];
  if (value === undefined) throw new Error(`missing value for --${name}`);
  return value;
}

const config = {
  impl: argValue('impl', 'native'), // native | js_join | js_flat | js_buffer
  retention: argValue('retention', 'retained'), // retained | bounded
  turns: Number(argValue('turns', '650')),
  lines: Number(argValue('lines', '1000')),
  viewportUnits: Number(argValue('viewport-units', '1920')),
  boundedTurns: Number(argValue('bounded-turns', '8')),
};
if (!['native', 'js_join', 'js_flat', 'js_buffer'].includes(config.impl)) {
  throw new Error('bad implementation');
}
if (!['retained', 'bounded'].includes(config.retention)) {
  throw new Error('bad retention');
}
if (!Number.isInteger(config.turns) || config.turns < 1) throw new Error('bad turns');
if (!Number.isInteger(config.lines) || config.lines < 0 || config.lines > 1000) {
  throw new Error('bad lines');
}
if (!Number.isInteger(config.viewportUnits) || config.viewportUnits < 1) {
  throw new Error('bad viewport');
}
if (!Number.isInteger(config.boundedTurns) || config.boundedTurns < 1) {
  throw new Error('bad bounded turns');
}

const retained = config.retention === 'retained';

function stockJoinReply(turn, lines) {
  const parts = new Array(lines);
  for (let j = 0; j < lines; j += 1) {
    parts[j] = `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  return `\`\`\`ts\n${parts.join('')}\`\`\`\nENDREPLY${String(turn).padStart(4, '0')}`;
}

function stockFlatReply(turn, lines) {
  let value = '```ts\n';
  for (let j = 0; j < lines; j += 1) {
    value += `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  value += `\`\`\`\nENDREPLY${String(turn).padStart(4, '0')}`;
  return value;
}

function stockBufferReply(turn, lines, buffer) {
  let offset = 0;
  const writeLiteral = (text) => {
    offset += buffer.write(text, offset, 'latin1');
  };
  const writeNumber = (value) => {
    offset += buffer.write(String(value), offset, 'latin1');
  };
  writeLiteral('```ts\n');
  for (let j = 0; j < lines; j += 1) {
    writeLiteral('const record_');
    writeNumber(turn);
    writeLiteral('_');
    writeNumber(j);
    writeLiteral(' = {name:"sample", count:');
    writeNumber(j * 13);
    writeLiteral('};\n');
  }
  writeLiteral('```\nENDREPLY');
  writeLiteral(String(turn).padStart(4, '0'));
  return buffer.toString('latin1', 0, offset);
}

function decimalDigits(value) {
  return String(value).length;
}

function expectedLength(turn, lines) {
  const lineMid = ' = {name:"sample", count:'.length;
  const lineHead = 'const record_'.length;
  let total = 6 + 12 + 4;
  const turnDigits = decimalDigits(turn);
  for (let j = 0; j < lines; j += 1) {
    total += lineHead + turnDigits + 1 + decimalDigits(j) + lineMid + decimalDigits(j * 13) + 3;
  }
  return total;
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

async function main() {
  const result = {
    scenario: config.impl,
    impl: config.impl,
    retention: config.retention,
    turns: config.turns,
    lines: config.lines,
    viewport_units: config.viewportUnits,
    bounded_turns: config.boundedTurns,
    node: process.versions.node,
    napi: process.versions.napi,
    ok: false,
    content_ok: false,
    unique_turn_markers_verified: false,
    distinct_turn_markers: 0,
    copies: {},
    native_live_bytes_peak: null,
    native_live_bytes_at_end: null,
    native_live_cap_bytes: null,
    native_total_generated_bytes: null,
    native_final_stats: null,
    samples: 0,
    elapsed_ms: {},
    baseline: null,
    peak: null,
    end_before_gc: null,
    end_after_gc: null,
    end_after_release: null,
    error: null,
  };
  let exitCode = 0;
  try {
    const addon = config.impl === 'native' ? loadAddon() : null;
    const setupStart = process.hrtime.bigint();
    let buffer = null;
    if (config.impl === 'js_buffer') {
      buffer = Buffer.allocUnsafe(65536);
    }
    if (addon) {
      const capabilities = JSON.parse(addon.capabilities());
      if (!capabilities.external_string_latin1 || capabilities.max_lines !== 1000) {
        throw new Error('unexpected direct addon capability');
      }
    }
    const setupMs = Number(process.hrtime.bigint() - setupStart) / 1e6;
    await forceGc(8);
    const baseline = memorySample();
    result.baseline = baseline;
    const peak = makePeak(baseline);
    let samples = 1;
    const kept = retained ? new Array(config.turns) : new Array(config.boundedTurns);
    const markers = new Set();
    let contentOk = true;
    let viewportChecksum = 0;
    let outputBytes = 0;
    let nativeLivePeak = 0;
    let nativeLiveEnd = 0;
    const turnsStart = process.hrtime.bigint();
    for (let turn = 0; turn < config.turns; turn += 1) {
      let value;
      if (config.impl === 'native') {
        value = addon.reply(turn, config.lines);
      } else if (config.impl === 'js_join') {
        value = stockJoinReply(turn, config.lines);
      } else if (config.impl === 'js_flat') {
        value = stockFlatReply(turn, config.lines);
      } else {
        value = stockBufferReply(turn, config.lines, buffer);
      }
      const marker = `ENDREPLY${String(turn).padStart(4, '0')}`;
      if (value.length !== expectedLength(turn, config.lines)) contentOk = false;
      if (!value.startsWith('```ts\nconst record_') && config.lines > 0) contentOk = false;
      if (!value.endsWith(marker)) contentOk = false;
      if (markers.has(marker)) contentOk = false;
      markers.add(marker);
      outputBytes += value.length;
      if (value.length > config.viewportUnits) {
        const offset = (turn * 7919) % (value.length - config.viewportUnits);
        const viewport = value.slice(offset, offset + config.viewportUnits);
        if (viewport.length !== config.viewportUnits) contentOk = false;
        for (let i = 0; i < viewport.length; i += 1) {
          viewportChecksum = (viewportChecksum * 33 + viewport.charCodeAt(i)) >>> 0;
        }
      } else {
        contentOk = false;
      }
      if (retained) kept[turn] = value;
      else kept[turn % config.boundedTurns] = value;
      value = null;
      if (addon) {
        const live = parseStats(addon.stats());
        if (live.live_bytes > nativeLivePeak) nativeLivePeak = live.live_bytes;
        nativeLiveEnd = live.live_bytes;
        if (live.live_bytes > live.max_live_bytes) contentOk = false;
      }
      const sample = memorySample();
      updatePeak(peak, sample);
      samples += 1;
    }
    const turnsMs = Number(process.hrtime.bigint() - turnsStart) / 1e6;
    const endBeforeGc = memorySample();
    updatePeak(peak, endBeforeGc);
    samples += 1;

    const gcStart = process.hrtime.bigint();
    await forceGc(4);
    const gcMs = Number(process.hrtime.bigint() - gcStart) / 1e6;
    const endAfterGc = memorySample();
    samples += 1;

    let nativeFinalStats = null;
    if (addon) {
      const beforeRelease = parseStats(addon.stats());
      if (beforeRelease.total_generated_bytes !== outputBytes) {
        throw new Error('native generated bytes do not match output');
      }
      result.native_live_cap_bytes = beforeRelease.max_live_bytes;
      result.native_total_generated_bytes = beforeRelease.total_generated_bytes;
      kept.length = 0;
      for (let pass = 0; pass < 50; pass += 1) {
        await forceGc(2);
        const stats = parseStats(addon.stats());
        if (stats.live_bytes === 0 && stats.live_strings === 0) break;
      }
      nativeFinalStats = parseStats(addon.stats());
      result.native_final_stats = nativeFinalStats;
      if (nativeFinalStats.live_bytes !== 0 || nativeFinalStats.live_strings !== 0) {
        throw new Error('native live bytes remain after cleanup');
      }
      if (nativeFinalStats.total_released !== nativeFinalStats.total_generated) {
        throw new Error('native release mismatch');
      }
      if (nativeFinalStats.copied_events !== 0) throw new Error('native copied event');
    } else {
      kept.length = 0;
      await forceGc(4);
    }
    const endAfterRelease = memorySample();
    const wrapperBytesPerTurn = 22;
    const lineBytes = Math.max(0, outputBytes - config.turns * wrapperBytesPerTurn);
    let copies;
    if (config.impl === 'native') {
      copies = {
        final_generated_bytes: outputBytes,
        intermediate_bytes: 0,
        total_charged_bytes: outputBytes,
        charge_model: 'one direct Rust write into final owned Box slice; no file or JS intermediate',
      };
    } else if (config.impl === 'js_buffer') {
      copies = {
        buffer_write_bytes: outputBytes,
        string_copy_bytes: outputBytes,
        intermediate_bytes: outputBytes,
        total_charged_bytes: outputBytes * 2,
        charge_model: 'JS writes bytes to reusable Buffer then Buffer.toString(latin1) copies final JS string',
      };
    } else {
      copies = {
        line_construction_bytes: lineBytes,
        final_output_bytes: outputBytes,
        intermediate_bytes: lineBytes,
        total_charged_bytes: lineBytes + outputBytes,
        charge_model: 'JS line strings plus final output string (engine-internal rope/intermediate copies not separately observable)',
      };
    }
    result.copies = copies;
    result.native_live_bytes_peak = addon ? nativeLivePeak : null;
    result.native_live_bytes_at_end = addon ? nativeLiveEnd : null;
    result.content_ok = contentOk && viewportChecksum !== 0;
    result.unique_turn_markers_verified = markers.size === config.turns;
    result.distinct_turn_markers = markers.size;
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
    if (!result.content_ok) throw new Error('content/viewport check failed');
    if (!result.unique_turn_markers_verified) throw new Error('turn markers not unique');
    result.ok = true;
    process.stdout.write(
      `${config.impl}/${config.retention}: peakPSS=${peak.pss_kib}KiB anon=${peak.pss_anon_kib}KiB ` +
        `heap=${peak.heap_used_bytes}B nativeLive=${result.native_live_bytes_peak} ` +
        `markers=${markers.size} turns=${turnsMs.toFixed(0)}ms\n`,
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
