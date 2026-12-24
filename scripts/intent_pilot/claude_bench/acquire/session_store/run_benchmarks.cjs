'use strict';

// Run benchmark.cjs under Node 20 and Bun 1.5.0, then merge into report.json.

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const ROOT = __dirname;
const DEFAULT_BUN = '/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun';

function parseArgs(argv) {
  const options = {
    output: path.join(ROOT, 'report.json'),
    node: process.env.NODE_BIN || 'node',
    bun: process.env.BUN_BIN || DEFAULT_BUN,
  };
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--output') options.output = argv[++i];
    else if (argv[i] === '--node') options.node = argv[++i];
    else if (argv[i] === '--bun') options.bun = argv[++i];
    else throw new Error(`unknown argument ${argv[i]}`);
  }
  return options;
}

function runRuntime(binary, outputPath) {
  const result = spawnSync(binary, [path.join(ROOT, 'benchmark.cjs'), '--output', outputPath], {
    encoding: 'utf8',
    cwd: ROOT,
  });
  if (result.status !== 0) {
    throw new Error(`${binary} benchmark failed (${result.status}): ${result.stderr}`);
  }
  return JSON.parse(fs.readFileSync(outputPath, 'utf8'));
}

function main() {
  const options = parseArgs(process.argv.slice(2));
  const temp = fs.mkdtempSync(path.join('/tmp/opencode', 'session-store-bench-merge-'));
  try {
    const nodeResult = runRuntime(options.node, path.join(temp, 'node.json'));
    const bunResult = runRuntime(options.bun, path.join(temp, 'bun.json'));
    const identical = JSON.stringify(nodeResult.dataset) === JSON.stringify(bunResult.dataset);
    if (!identical) {
      throw new Error('Node and Bun produced different deterministic datasets');
    }
    const report = {
      schema: 'ozma.claude_bench.session_store.benchmark/1',
      host: {
        platform: process.platform,
        arch: process.arch,
        cpus: os.cpus().length,
      },
      dataset: nodeResult.dataset,
      runtimes: {
        node: nodeResult,
        bun: bunResult,
      },
      cross_runtime: {
        dataset_identical: identical,
        transcript_sha256_match:
          nodeResult.dataset.transcript_sha256 === bunResult.dataset.transcript_sha256,
      },
    };
    fs.writeFileSync(options.output, JSON.stringify(report, null, 2) + '\n');
    process.stdout.write(JSON.stringify({
      output: options.output,
      dataset: report.dataset,
      node: {
        version: nodeResult.runtime.version,
        create_ms: nodeResult.create.wall_ms,
        map_ms: nodeResult.map.open_ms,
        viewport_ms: nodeResult.viewport_reads.wall_ms,
        memory_kb: nodeResult.memory_kb.after_reads,
      },
      bun: {
        version: bunResult.runtime.version,
        create_ms: bunResult.create.wall_ms,
        map_ms: bunResult.map.open_ms,
        viewport_ms: bunResult.viewport_reads.wall_ms,
        memory_kb: bunResult.memory_kb.after_reads,
      },
    }) + '\n');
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
