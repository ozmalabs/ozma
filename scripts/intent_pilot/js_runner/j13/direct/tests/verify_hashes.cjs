'use strict';

const crypto = require('crypto');
const {
  loadAddon,
  parseStats,
  writeJsonIfRequested,
  forceGc,
  waitForStats,
} = require('./common.cjs');

const addon = loadAddon();
const results = {
  suite: 'validation',
  ok: false,
  turns: 650,
  lines: 1000,
  checks: 0,
  distinct_hashes: 0,
  viewport_units: 1920,
  content_ok: false,
  stock_join_equal: false,
  stock_buffer_equal: false,
  final_stats: null,
  error: null,
};

function stockJoinReply(turn, lines) {
  const parts = new Array(lines);
  for (let j = 0; j < lines; j += 1) {
    parts[j] = `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  return `\`\`\`ts\n${parts.join('')}\`\`\`\nENDREPLY${String(turn).padStart(4, '0')}`;
}

function stockBufferReply(turn, lines, buffer) {
  let offset = 0;
  function writeLiteral(text) {
    offset += buffer.write(text, offset, 'latin1');
  }
  function writeNumber(value) {
    const text = String(value);
    offset += buffer.write(text, offset, 'latin1');
  }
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
  const marker = String(turn).padStart(4, '0');
  writeLiteral(marker);
  return buffer.toString('latin1', 0, offset);
}

function viewportChecksum(text, offset, length) {
  let checksum = 0;
  for (let i = 0; i < length; i += 1) {
    checksum = (checksum * 33 + text.charCodeAt(offset + i)) >>> 0;
  }
  return checksum;
}

function validateTurn(turn, replyBuffer) {
  const lines = 1000;
  const native = addon.reply(turn, lines);
  const stockJoin = stockJoinReply(turn, lines);
  const stockBuffer = stockBufferReply(turn, lines, replyBuffer);
  results.checks += 1;
  if (native !== stockJoin || native !== stockBuffer) {
    throw new Error(`turn ${turn} semantic mismatch`);
  }
  if (native.length !== stockJoin.length) throw new Error(`turn ${turn} length mismatch`);
  const digest = crypto.createHash('sha256').update(native, 'latin1').digest('hex');
  const viewportOffset = (turn * 7919) % (native.length - 1920);
  const expectedView = stockJoin.slice(viewportOffset, viewportOffset + 1920);
  const view = native.slice(viewportOffset, viewportOffset + 1920);
  if (view !== expectedView) throw new Error(`turn ${turn} viewport mismatch`);
  if (
    viewportChecksum(native, viewportOffset, 1920) !==
    viewportChecksum(stockJoin, viewportOffset, 1920)
  ) {
    throw new Error(`turn ${turn} viewport checksum mismatch`);
  }
  results.checks += 2;
  return digest;
}

async function main() {
  const hashes = new Set();
  const replyBuffer = Buffer.allocUnsafe(65536);
  let contentOk = true;
  let joinEqual = true;
  let bufferEqual = true;
  for (let turn = 0; turn < 650; turn += 1) {
    const digest = validateTurn(turn, replyBuffer);
    if (hashes.has(digest)) throw new Error(`duplicate hash at turn ${turn}`);
    hashes.add(digest);
    if (turn % 50 === 49) await forceGc(2);
  }
  results.distinct_hashes = hashes.size;
  results.content_ok = contentOk;
  results.stock_join_equal = joinEqual;
  results.stock_buffer_equal = bufferEqual;
  if (hashes.size !== 650) throw new Error('650 distinct hashes not verified');
  if (!contentOk || !joinEqual || !bufferEqual) throw new Error('content validation failed');
  const finalStats = await waitForStats(
    (stats) => stats.live_bytes === 0 && stats.live_strings === 0,
    addon,
    'validation replies finalized',
  );
  results.final_stats = finalStats;
  results.ok = true;
  process.stdout.write(
    `validation ok: 650 turns x1000 lines, ${hashes.size} distinct sha256, ` +
      `join/buffer/viewport equal, final live 0\n`,
  );
}

(async () => {
  let exitCode = 0;
  try {
    await main();
  } catch (error) {
    exitCode = 1;
    results.error = {
      name: error && error.name,
      message: String(error && error.message).replace(/\/tmp\/[^\s']+/g, '<private-tmp>'),
    };
    process.stderr.write(`validation FAILED: ${error && error.stack ? error.stack : error}\n`);
  }
  writeJsonIfRequested(process.argv, results);
  process.exitCode = exitCode;
})();
