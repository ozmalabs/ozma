'use strict';
/*
 * Mixed-placement UI host.  The host owns display formatting, Intl, and
 * callback traces.  `step` comes either from the classic JS source (js), or
 * from a retained native child (single/batch).  No fallback or replay exists.
 */
const fs = require('node:fs');
const crypto = require('node:crypto');
const { spawn } = require('node:child_process');

function hostError(kind, message) {
  const error = new Error(message);
  error.kind = kind;
  return error;
}

function round3(n) {
  return Number(n.toFixed(3));
}

function runtimeId() {
  if (process.versions && process.versions.bun) return `bun ${process.versions.bun}`;
  return `node ${process.versions.node}`;
}

function emitLine(value) {
  fs.writeSync(1, JSON.stringify(value) + '\n');
}

function parseArgs(argv) {
  const opts = {
    source: null,
    events: null,
    mode: null,
    worker: null,
    batchSize: 64,
    timeoutMs: 5000,
    sampleAfter: null,
    sampleHold: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--source') opts.source = argv[++i];
    else if (arg === '--events') opts.events = argv[++i];
    else if (arg === '--mode') opts.mode = argv[++i];
    else if (arg === '--worker') opts.worker = argv[++i];
    else if (arg === '--batch-size') opts.batchSize = Number(argv[++i]);
    else if (arg === '--timeout-ms') opts.timeoutMs = Number(argv[++i]);
    else if (arg === '--sample-after') opts.sampleAfter = Number(argv[++i]);
    else if (arg === '--sample-hold') opts.sampleHold = true;
    else throw hostError('config', `unknown argument: ${arg}`);
  }
  if (!opts.source || !opts.events || !opts.mode) {
    throw hostError('config', '--source, --events and --mode are required');
  }
  if (!['js', 'single', 'batch'].includes(opts.mode)) {
    throw hostError('config', `unknown mode: ${opts.mode}`);
  }
  if (opts.mode !== 'js' && !opts.worker) {
    throw hostError('config', '--worker is required for retained modes');
  }
  if (!Number.isInteger(opts.batchSize) || opts.batchSize < 1) {
    throw hostError('config', `invalid batch size: ${opts.batchSize}`);
  }
  if (!Number.isFinite(opts.timeoutMs) || opts.timeoutMs <= 0) {
    throw hostError('config', `invalid timeout: ${opts.timeoutMs}`);
  }
  if (opts.sampleAfter !== null &&
      (!Number.isInteger(opts.sampleAfter) || opts.sampleAfter < 0)) {
    throw hostError('config', `invalid sample-after: ${opts.sampleAfter}`);
  }
  return opts;
}

function loadEvents(path) {
  const text = fs.readFileSync(path, 'utf8').replace(/^\uFEFF/, '');
  const events = [];
  for (const [index, raw] of text.split(/\r?\n/).entries()) {
    if (!raw.trim()) continue;
    let event;
    try {
      event = JSON.parse(raw);
    } catch (error) {
      throw hostError('input', `line ${index + 1}: ${error.message}`);
    }
    if (!Array.isArray(event)) {
      throw hostError('input', `line ${index + 1}: event is not an array`);
    }
    events.push(event);
  }
  return events;
}

function loadStep(path) {
  const source = fs.readFileSync(path, 'utf8').replace(/^\uFEFF/, '');
  let step;
  try {
    step = new Function(source + '\n;return typeof step === "function" ? step : undefined;')();
  } catch (error) {
    throw hostError('source', `source evaluation failed: ${error.message}`);
  }
  if (typeof step !== 'function') {
    throw hostError('source', 'source does not define function step(event)');
  }
  return step;
}

function validateResult(value, origin) {
  if (typeof value === 'number' && Number.isInteger(value)) return value;
  if (Array.isArray(value)) return value;
  throw hostError('protocol', `${origin} returned a value that is neither an integer nor an array`);
}

function createUi() {
  const numberFormat = new Intl.NumberFormat('en-US', { maximumFractionDigits: 6 });
  const collator = new Intl.Collator('en-US', { usage: 'sort', sensitivity: 'variant', numeric: true });
  const listFormat = typeof Intl.ListFormat === 'function'
    ? new Intl.ListFormat('en-US', { style: 'long', type: 'conjunction' })
    : { format: (items) => items.join(', ') };
  const rows = new Map();
  const displayHash = crypto.createHash('sha256');
  const callbackHash = crypto.createHash('sha256');
  let displays = 0;
  let callbacks = 0;
  let firstDisplay = null;
  let lastDisplay = null;
  let firstCallback = null;
  let lastCallback = null;

  function formatScalar(value) {
    if (typeof value === 'number') {
      if (Number.isFinite(value)) return numberFormat.format(value);
      return String(value);
    }
    if (typeof value === 'string') return value;
    if (typeof value === 'boolean') return value ? 'true' : 'false';
    if (value === null) return 'null';
    if (value === undefined) return 'undefined';
    return JSON.stringify(value);
  }

  function formatItem(value) {
    if (value !== null && typeof value === 'object') return JSON.stringify(value);
    return formatScalar(value);
  }

  function formatTags(tags) {
    if (!Array.isArray(tags)) return formatScalar(tags);
    const labels = tags.map((tag) => String(tag)).sort((a, b) => collator.compare(a, b));
    return listFormat.format(labels);
  }

  function node(tag, attrs, children) {
    return {
      tag,
      attrs: attrs || {},
      children: (children || []).filter((child) => child !== undefined && child !== null),
    };
  }

  function truncated(value) {
    const text = JSON.stringify(value);
    return text.length > 512 ? text.slice(0, 509) + '...' : text;
  }

  function commitDisplay(display) {
    const serialized = JSON.stringify(display);
    displays++;
    if (firstDisplay === null) firstDisplay = truncated(display);
    lastDisplay = truncated(display);
    displayHash.update(serialized + '\n');
  }

  function commitCallback(name, payload) {
    callbacks++;
    const entry = { sequence: callbacks, name, payload };
    if (firstCallback === null) firstCallback = truncated(entry);
    lastCallback = truncated(entry);
    callbackHash.update(JSON.stringify(entry) + '\n');
  }

  function record(event, result) {
    const op = event[0];
    let display;
    let callback;
    if (op === 0) {
      const id = String(event[1]);
      const scoreText = formatScalar(event[2]);
      const tagsText = formatTags(event[3]);
      rows.set(id, { score: scoreText, tags: tagsText });
      display = node('section', { class: 'put', id, rows: String(rows.size) }, [
        node('h2', {}, [`Put ${id}`]),
        node('p', { class: 'score' }, [scoreText]),
        node('p', { class: 'tags' }, [tagsText]),
        node('output', { class: 'result' }, [formatScalar(result)]),
      ]);
      callback = {
        name: 'onPut',
        payload: { id, score: scoreText, tags: tagsText, result },
      };
    } else if (op === 1) {
      const id = String(event[1]);
      rows.delete(id);
      display = node('section', { class: 'remove', id, rows: String(rows.size) }, [
        node('h2', {}, [`Remove ${id}`]),
        node('output', { class: 'result' }, [formatScalar(result)]),
      ]);
      callback = { name: 'onRemove', payload: { id, result } };
    } else if (op === 2) {
      const thresholdText = formatScalar(event[1]);
      const tagText = String(event[2]);
      const limitText = formatScalar(event[3]);
      const items = Array.isArray(result) ? result : [result];
      const formattedItems = items.map(formatItem);
      display = node('section', {
        class: 'query',
        tag: tagText,
        count: String(items.length),
        rows: String(rows.size),
      }, [
        node('h2', {}, [`Query ${tagText}`]),
        node('p', { class: 'bounds' }, [`score >= ${thresholdText}; limit ${limitText}`]),
        node('ul', { class: 'results' }, formattedItems.map(
          (text, index) => node('li', { index: String(index) }, [text]),
        )),
        node('output', { class: 'result' }, [formatScalar(result)]),
      ]);
      callback = {
        name: 'onQuery',
        payload: {
          threshold: thresholdText,
          tag: tagText,
          limit: limitText,
          count: items.length,
          items: formattedItems,
          result,
        },
      };
    } else {
      display = node('section', { class: 'event', op: String(op), rows: String(rows.size) }, [
        node('pre', { class: 'event' }, [JSON.stringify(event)]),
        node('output', { class: 'result' }, [formatScalar(result)]),
      ]);
      callback = { name: 'onEvent', payload: { op, event, result } };
    }
    commitDisplay(display);
    commitCallback(callback.name, callback.payload);
  }

  function stats() {
    return {
      display_sha256: displayHash.digest('hex'),
      callback_sha256: callbackHash.digest('hex'),
      displays,
      callbacks,
      samples: {
        first_display: firstDisplay,
        last_display: lastDisplay,
        first_callback: firstCallback,
        last_callback: lastCallback,
      },
    };
  }

  return { record, stats };
}

class WorkerSession {
  constructor(workerPath, timeoutMs) {
    this.timeoutMs = timeoutMs;
    this.lines = [];
    this.waiters = [];
    this.buffer = '';
    this.responseBytes = 0;
    this.failure = null;
    this.allowEof = false;
    this.eof = false;
    this.closed = false;
    this.exit = null;
    this.stderr = '';
    this.aborted = false;
    this.child = spawn(workerPath, [], { stdio: ['pipe', 'pipe', 'pipe'] });
    this.closedPromise = new Promise((resolve) => {
      this.resolveClosed = resolve;
    });
    this.spawned = new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const error = this.fail(hostError('timeout', `worker spawn timeout after ${timeoutMs} ms`));
        reject(error);
      }, timeoutMs);
      this.child.once('spawn', () => {
        clearTimeout(timer);
        resolve();
      });
      this.child.once('error', (error) => {
        clearTimeout(timer);
        const wrapped = this.fail(hostError('spawn', `worker spawn failed: ${error.message}`));
        reject(wrapped);
      });
    });
    this.child.on('error', (error) => {
      this.fail(hostError('worker_error', `worker error: ${error.message}`));
    });
    this.child.stdout.on('data', (chunk) => this.onStdout(chunk));
    this.child.stdout.on('end', () => this.onStdoutEnd());
    this.child.stdout.on('error', (error) => {
      this.fail(hostError('worker_io', `worker stdout error: ${error.message}`));
    });
    this.child.stderr.on('data', (chunk) => {
      if (this.stderr.length < 4096) {
        this.stderr += chunk.toString('utf8').slice(0, 4096 - this.stderr.length);
      }
    });
    this.child.stderr.on('error', () => {});
    this.child.stdin.on('error', (error) => {
      if (!this.allowEof) {
        this.fail(hostError('worker_io', `worker stdin error: ${error.message}`));
      }
    });
    this.child.on('close', (code, signal) => {
      this.closed = true;
      this.exit = { code, signal };
      if (!this.allowEof && !this.failure) {
        this.fail(hostError('worker_exit', `worker exited early (code ${code}, signal ${signal})`));
      } else if (this.allowEof && (code !== 0 || signal)) {
        this.fail(hostError('worker_exit', `worker exited abnormally (code ${code}, signal ${signal})`));
      }
      this.resolveClosed();
    });
  }

  fail(error) {
    if (this.failure) return this.failure;
    if (!(error instanceof Error)) error = new Error(String(error));
    if (!error.kind) error.kind = 'worker';
    this.failure = error;
    const waiters = this.waiters.splice(0);
    for (const waiter of waiters) {
      clearTimeout(waiter.timer);
      waiter.reject(error);
    }
    this.abort();
    return error;
  }

  abort() {
    if (this.aborted) return;
    this.aborted = true;
    try { this.child.stdin.destroy(); } catch (_) {}
    try {
      if (this.child.exitCode === null && this.child.signalCode === null) {
        this.child.kill('SIGKILL');
      }
    } catch (_) {}
  }

  onStdout(chunk) {
    this.responseBytes += chunk.length;
    this.buffer += chunk.toString('utf8');
    let index;
    while ((index = this.buffer.indexOf('\n')) >= 0) {
      let line = this.buffer.slice(0, index);
      this.buffer = this.buffer.slice(index + 1);
      if (line.endsWith('\r')) line = line.slice(0, -1);
      this.pushLine(line);
    }
  }

  pushLine(line) {
    if (this.waiters.length) {
      const waiter = this.waiters.shift();
      clearTimeout(waiter.timer);
      waiter.resolve(line);
    } else {
      this.lines.push(line);
    }
  }

  onStdoutEnd() {
    this.eof = true;
    if (this.buffer.length) {
      this.buffer = '';
      this.fail(hostError('protocol', 'worker stdout ended with an incomplete line'));
    } else if (!this.allowEof && !this.failure) {
      this.fail(hostError('worker_exit', 'worker closed stdout before completing all responses'));
    }
  }

  async awaitSpawn() {
    await this.spawned;
  }

  write(payload) {
    if (this.failure) return Promise.reject(this.failure);
    return new Promise((resolve, reject) => {
      let done = false;
      const timer = setTimeout(() => {
        finish(hostError('timeout', `worker write timeout after ${this.timeoutMs} ms`));
      }, this.timeoutMs);
      const finish = (error) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        if (error) reject(this.fail(error));
        else resolve();
      };
      try {
        this.child.stdin.write(payload, 'utf8', (error) => {
          if (error) finish(hostError('worker_io', `worker write failed: ${error.message}`));
          else finish(null);
        });
      } catch (error) {
        finish(hostError('worker_io', `worker write failed: ${error.message}`));
      }
    });
  }

  nextLine() {
    if (this.lines.length) return Promise.resolve(this.lines.shift());
    if (this.failure) return Promise.reject(this.failure);
    if (this.eof) return Promise.reject(this.fail(hostError('worker_exit', 'worker stdout ended')));
    return new Promise((resolve, reject) => {
      const waiter = { resolve, reject, timer: null };
      waiter.timer = setTimeout(() => {
        const index = this.waiters.indexOf(waiter);
        if (index >= 0) this.waiters.splice(index, 1);
        const error = this.fail(hostError('timeout', `worker response timeout after ${this.timeoutMs} ms`));
        reject(error);
      }, this.timeoutMs);
      this.waiters.push(waiter);
    });
  }

  async finish() {
    if (this.failure) throw this.failure;
    if (this.lines.length) {
      throw this.fail(hostError('protocol', `worker emitted ${this.lines.length} unexpected extra line(s)`));
    }
    this.allowEof = true;
    try {
      this.child.stdin.end();
    } catch (error) {
      throw this.fail(hostError('worker_io', `closing worker stdin failed: ${error.message}`));
    }
    let timer;
    const timeout = new Promise((_, reject) => {
      timer = setTimeout(() => {
        const error = this.fail(hostError('timeout', `worker exit timeout after ${this.timeoutMs} ms`));
        reject(error);
      }, this.timeoutMs);
    });
    try {
      await Promise.race([this.closedPromise, timeout]);
      if (this.failure) throw this.failure;
      if (!this.exit || this.exit.code !== 0 || this.exit.signal) {
        throw this.fail(hostError(
          'worker_exit',
          `worker exited with code ${this.exit && this.exit.code}, signal ${this.exit && this.exit.signal}`,
        ));
      }
      if (this.buffer.length) {
        throw this.fail(hostError('protocol', 'worker stdout ended with an incomplete line'));
      }
      if (this.lines.length) {
        throw this.fail(hostError('protocol', `worker emitted ${this.lines.length} unexpected extra line(s)`));
      }
    } finally {
      clearTimeout(timer);
    }
  }
}

function waitForRelease(timeoutMs) {
  return new Promise((resolve, reject) => {
    let done = false;
    let buffer = '';
    const timer = setTimeout(() => {
      finish(hostError('timeout', `sample release timeout after ${timeoutMs} ms`));
    }, timeoutMs);
    const finish = (error) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      process.stdin.removeListener('data', onData);
      process.stdin.removeListener('end', onEnd);
      process.stdin.pause();
      try { process.stdin.unref(); } catch (_) {}
      try { process.stdin.destroy(); } catch (_) {}
      if (error) reject(error);
      else resolve();
    };
    const onData = (chunk) => {
      buffer += chunk.toString('utf8');
      if (buffer.includes('\n')) finish(null);
    };
    const onEnd = () => finish(hostError('sample', 'sample control stdin closed'));
    process.stdin.resume();
    process.stdin.on('data', onData);
    process.stdin.once('end', onEnd);
  });
}

async function main() {
  let opts = null;
  let session = null;
  let dispatched = 0;
  let completed = 0;
  const wire = {
    request_bytes: 0,
    response_bytes: 0,
    total_bytes: 0,
    crossings: 0,
    write_chunks: 0,
    response_lines: 0,
    events: 0,
  };
  try {
    opts = parseArgs(process.argv.slice(2));
    const started = performance.now();
    const events = loadEvents(opts.events);
    const step = opts.mode === 'js' ? loadStep(opts.source) : null;
    const loadMs = round3(performance.now() - started);
    const ui = createUi();
    const selected = opts.sampleAfter === null ? events : events.slice(0, opts.sampleAfter);

    const initStart = performance.now();
    if (opts.mode !== 'js') {
      session = new WorkerSession(opts.worker, opts.timeoutMs);
      await session.awaitSpawn();
    }
    const initMs = round3(performance.now() - initStart);
    const processStart = performance.now();

    if (opts.mode === 'js') {
      for (const event of selected) {
        let result;
        try {
          result = step(event);
        } catch (error) {
          throw hostError('source', `step threw: ${error.message}`);
        }
        result = validateResult(result, 'step');
        ui.record(event, result);
        completed++;
      }
    } else if (opts.mode === 'single') {
      for (const event of selected) {
        const payload = JSON.stringify(event) + '\n';
        dispatched++;
        await session.write(payload);
        wire.request_bytes += Buffer.byteLength(payload);
        wire.write_chunks++;
        const response = await session.nextLine();
        wire.response_lines++;
        let result;
        try {
          result = JSON.parse(response);
        } catch (error) {
          throw hostError('protocol', `invalid worker JSON: ${error.message}`);
        }
        result = validateResult(result, 'worker');
        ui.record(event, result);
        completed++;
        wire.crossings++;
      }
    } else if (opts.mode === 'batch') {
      for (let offset = 0; offset < selected.length; offset += opts.batchSize) {
        const chunk = selected.slice(offset, offset + opts.batchSize);
        const payload = chunk.map((event) => JSON.stringify(event)).join('\n') + '\n';
        dispatched += chunk.length;
        await session.write(payload);
        wire.request_bytes += Buffer.byteLength(payload);
        wire.write_chunks++;
        for (let index = 0; index < chunk.length; index++) {
          const response = await session.nextLine();
          wire.response_lines++;
          let result;
          try {
            result = JSON.parse(response);
          } catch (error) {
            throw hostError('protocol', `invalid worker JSON: ${error.message}`);
          }
          result = validateResult(result, 'worker');
          ui.record(chunk[index], result);
          completed++;
        }
        wire.crossings++;
      }
    }
    const processMs = round3(performance.now() - processStart);

    if (opts.sampleHold) {
      wire.response_bytes = session ? session.responseBytes : 0;
      wire.total_bytes = wire.request_bytes + wire.response_bytes;
      wire.events = selected.length;
      emitLine({
        sample_ready: true,
        pid: process.pid,
        runtime: runtimeId(),
        mode: opts.mode,
        processed: completed,
        events: selected.length,
        wire,
      });
      await waitForRelease(opts.timeoutMs);
    }

    const shutdownStart = performance.now();
    if (session) await session.finish();
    wire.response_bytes = session ? session.responseBytes : 0;
    wire.total_bytes = wire.request_bytes + wire.response_bytes;
    wire.events = selected.length;
    const shutdownMs = round3(performance.now() - shutdownStart);
    const totalMs = round3(performance.now() - started);
    const trace = ui.stats();
    emitLine({
      ok: true,
      runtime: runtimeId(),
      mode: opts.mode,
      batch_size: opts.mode === 'batch' ? opts.batchSize : 1,
      events: selected.length,
      total_input_events: events.length,
      wire: {
        ...wire,
        bytes_per_event: selected.length ? round3(wire.total_bytes / selected.length) : 0,
      },
      timing_ms: {
        load: loadMs,
        init: initMs,
        process: processMs,
        shutdown: shutdownMs,
        total: totalMs,
      },
      trace,
      fallback: false,
      replay: false,
      replayed_events: 0,
      dispatched_events: dispatched,
      completed_events: completed,
      sample_mode: opts.sampleHold,
    });
  } catch (error) {
    if (session) session.abort();
    if (session) wire.response_bytes = session.responseBytes;
    wire.total_bytes = wire.request_bytes + wire.response_bytes;
    wire.events = dispatched;
    emitLine({
      ok: false,
      mode: opts ? opts.mode : null,
      runtime: runtimeId(),
      fallback: false,
      replay: false,
      replayed_events: 0,
      dispatched_events: dispatched,
      completed_events: completed,
      error: {
        kind: (error && error.kind) || 'error',
        message: error && error.message ? error.message : String(error),
      },
      wire,
    });
    process.exitCode = 2;
  }
}

main();
