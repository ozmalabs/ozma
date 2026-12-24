'use strict';

// Single-runtime 650-turn (~32 MiB) benchmark for the session store.
// Run directly with Node or Bun, or use run_benchmarks.cjs for both runtimes.

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const ROOT = __dirname;
const TURNS = 650;
const TARGET_MESSAGE_BYTES = 52000;
const VIEWPORT_STARTS = [0, 122, 244, 366, 488, 610];
const VIEWPORT_MESSAGES = 40;
const VIEWPORT_PASSES = 2;

function parseArgs(argv) {
  const options = { output: '' };
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--output') options.output = argv[++i];
    else throw new Error(`unknown argument ${argv[i]}`);
  }
  return options;
}

function findBuilder() {
  const candidates = [
    process.env.SESSION_STORE_BUILDER,
    path.join(ROOT, 'target', 'release', 'session-store-build'),
    path.join(ROOT, 'target', 'debug', 'session-store-build'),
  ].filter(Boolean);
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) return candidate;
  }
  throw new Error('session-store-build binary not found; run ./build.sh');
}

function sha256File(filePath) {
  const hash = crypto.createHash('sha256');
  const fd = fs.openSync(filePath, 'r');
  const chunk = Buffer.allocUnsafe(1024 * 1024);
  try {
    for (;;) {
      const read = fs.readSync(fd, chunk, 0, chunk.length, null);
      if (read === 0) break;
      hash.update(read === chunk.length ? chunk : chunk.subarray(0, read));
    }
  } finally {
    fs.closeSync(fd);
  }
  return hash.digest('hex');
}

function generateTurn(turn) {
  const marker = String(turn).padStart(4, '0');
  const lines = [];
  let bytes = 0;
  let lineIndex = 0;
  while (bytes < TARGET_MESSAGE_BYTES) {
    const lineNo = String(lineIndex).padStart(4, '0');
    let line;
    switch (lineIndex % 8) {
      case 0:
        line = `// turn ${marker} synthetic TypeScript transcript context line ${lineNo}`;
        break;
      case 1:
        line = `export function handler_${marker}_${lineNo}(state: SessionState, input: string): string {`;
        break;
      case 2:
        line = `  const marker = "TURN-${marker}-LINE-${lineNo}";`;
        break;
      case 3:
        line = `  if (input.length > state.limit) { state.limit = input.length; }`;
        break;
      case 4:
        line = '  const summary = `${marker}:${input.length}:${state.turns}`;';
        break;
      case 5:
        line = '  state.turns += 1; state.history.push(summary);';
        break;
      case 6:
        line = '  return summary + ":" + state.checksum().toString(16);';
        break;
      default:
        line = `} // end handler_${marker}_${lineNo}`;
        break;
    }
    lines.push(line);
    bytes += Buffer.byteLength(line) + 1;
    lineIndex++;
  }
  let text = lines.join('\n') + '\n';
  if (Buffer.byteLength(text) > TARGET_MESSAGE_BYTES) {
    // All generated content is ASCII, so byte slicing is UTF-8 safe.
    text = text.slice(0, TARGET_MESSAGE_BYTES - 1) + '\n';
  }
  assert.equal(Buffer.byteLength(text), TARGET_MESSAGE_BYTES);
  return text;
}

function generateInput(inputPath) {
  const fd = fs.openSync(inputPath, 'w');
  try {
    for (let turn = 0; turn < TURNS; turn++) {
      const text = generateTurn(turn);
      const line = JSON.stringify({
        role: turn % 2 === 0 ? 'user' : 'assistant',
        text,
      });
      fs.writeSync(fd, line + '\n');
    }
  } finally {
    fs.closeSync(fd);
  }
}

function memorySnapshotKb() {
  const smaps = fs.readFileSync('/proc/self/smaps_rollup', 'utf8');
  const status = fs.readFileSync('/proc/self/status', 'utf8');
  const field = (name, text) => {
    const match = new RegExp(`^${name}:\\s+(\\d+)\\s+kB$`, 'm').exec(text);
    if (!match) throw new Error(`missing ${name} in /proc`);
    return Number(match[1]);
  };
  return {
    pss_kb: field('Pss', smaps),
    rss_kb: field('Rss', smaps),
    pss_anon_kb: field('Pss_Anon', smaps),
    pss_file_kb: field('Pss_File', smaps),
    rss_hwm_kb: field('VmHWM', status),
  };
}

function main() {
  const options = parseArgs(process.argv.slice(2));
  const builder = findBuilder();
  const addon = require('./index.cjs');
  const base = fs.existsSync('/tmp/opencode') ? '/tmp/opencode' : os.tmpdir();
  const temp = fs.mkdtempSync(path.join(base, 'session-store-bench-'));
  try {
    const input = path.join(temp, 'turns.jsonl');
    const transcript = path.join(temp, 'turns.transcript');
    generateInput(input);
    const inputBytes = fs.statSync(input).size;

    const baseline = memorySnapshotKb();

    const createStart = performance.now();
    const built = spawnSync(builder, [input, transcript], { encoding: 'utf8' });
    const createMs = performance.now() - createStart;
    if (built.status !== 0) {
      throw new Error(`builder failed: ${built.stderr}`);
    }
    const summary = JSON.parse(built.stdout);
    const fileBytes = fs.statSync(transcript).size;
    const fileSha256 = sha256File(transcript);
    assert.equal(summary.records, TURNS);
    assert.equal(summary.bytes, fileBytes);
    assert.equal(summary.sha256, fileSha256);

    const mapStart = performance.now();
    const handle = addon.open(transcript);
    const mapMs = performance.now() - mapStart;
    const afterMap = memorySnapshotKb();

    const stats = JSON.parse(addon.stats(handle));
    assert.equal(stats.records, TURNS);
    assert.equal(stats.bytes, fileBytes);
    assert.equal(stats.generation, TURNS + 1);
    assert.equal(stats.integrity, 'ok');
    assert.equal(addon.count(handle), TURNS);

    const viewportStart = performance.now();
    let messagesRead = 0;
    let bytesCopied = 0;
    let checksum = 0;
    for (let pass = 0; pass < VIEWPORT_PASSES; pass++) {
      for (const start of VIEWPORT_STARTS) {
        for (let offset = 0; offset < VIEWPORT_MESSAGES; offset++) {
          const index = start + offset;
          const text = addon.read(handle, index);
          assert.equal(text.length, TARGET_MESSAGE_BYTES);
          const marker = String(index).padStart(4, '0');
          assert.equal(text.startsWith(`// turn ${marker} `), true);
          bytesCopied += TARGET_MESSAGE_BYTES;
          checksum = (checksum + text.charCodeAt(0) + text.length + index) >>> 0;
          messagesRead++;
        }
      }
    }
    const viewportMs = performance.now() - viewportStart;
    const afterReads = memorySnapshotKb();
    addon.close(handle);

    assert.equal(messagesRead, VIEWPORT_STARTS.length * VIEWPORT_MESSAGES * VIEWPORT_PASSES);

    const result = {
      runtime: process.versions.bun
        ? { name: 'bun', version: process.versions.bun }
        : { name: 'node', version: process.versions.node },
      dataset: {
        turns: TURNS,
        target_message_bytes: TARGET_MESSAGE_BYTES,
        payload_bytes: TURNS * TARGET_MESSAGE_BYTES,
        input_bytes: inputBytes,
        transcript_bytes: fileBytes,
        transcript_mib: Number((fileBytes / (1024 * 1024)).toFixed(3)),
        records: summary.records,
        transcript_sha256: fileSha256,
      },
      create: {
        builder: 'session-store-build',
        wall_ms: Number(createMs.toFixed(2)),
        append_calls: TURNS,
        bytes_written: fileBytes,
      },
      map: {
        open_ms: Number(mapMs.toFixed(2)),
        bytes_mapped: fileBytes,
      },
      viewport_reads: {
        viewports: VIEWPORT_STARTS.length * VIEWPORT_PASSES,
        viewport_messages: VIEWPORT_MESSAGES,
        messages: messagesRead,
        bytes_copied: bytesCopied,
        wall_ms: Number(viewportMs.toFixed(2)),
        us_per_message: Number(((viewportMs * 1000) / messagesRead).toFixed(2)),
        checksum,
      },
      memory_kb: {
        baseline,
        after_map: afterMap,
        after_reads: afterReads,
        delta_map_pss_kb: afterMap.pss_kb - baseline.pss_kb,
        delta_map_rss_kb: afterMap.rss_kb - baseline.rss_kb,
        delta_reads_pss_kb: afterReads.pss_kb - afterMap.pss_kb,
        delta_reads_rss_kb: afterReads.rss_kb - afterMap.rss_kb,
      },
      checks: {
        builder_exit_zero: true,
        stats_ok: true,
        viewport_content_verified: true,
        transcript_sha256_matches_builder: true,
      },
    };
    const encoded = JSON.stringify(result, null, 2) + '\n';
    if (options.output) {
      fs.writeFileSync(options.output, encoded);
    } else {
      process.stdout.write(encoded);
    }
  } finally {
    fs.rmSync(temp, { recursive: true, force: true });
  }
}

try {
  main();
} catch (error) {
  process.stderr.write((error && error.stack ? error.stack : String(error)) + '\n');
  process.exitCode = 1;
}
