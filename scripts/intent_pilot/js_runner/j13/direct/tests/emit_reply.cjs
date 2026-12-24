'use strict';

const { loadAddon } = require('./common.cjs');

const turn = Number(process.argv[2]);
const lines = Number(process.argv[3]);
if (!Number.isInteger(turn) || !Number.isInteger(lines)) {
  process.stderr.write('usage: emit_reply.cjs <integer turn> <integer lines>\n');
  process.exit(2);
}
const addon = loadAddon();
const reply = addon.reply(turn, lines);
process.stdout.write(Buffer.from(reply, 'latin1'));
