'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { createHash } = require('node:crypto');
const { execFileSync } = require('node:child_process');
const [selector, addonFd, nodeFd] = process.argv.slice(2);
const { native, inputs } = JSON.parse(fs.readFileSync(0, 'utf8'));
const sha = data => createHash('sha256').update(data).digest('hex');
const proc = fd => `/proc/self/fd/${fd}`;
const mapped = fd => {
  const { ino, dev } = fs.statSync(proc(fd));
  // Linux memfd lives on 00:01; require the executable mapping of that inode.
  return dev === 1 && fs.readFileSync('/proc/self/maps', 'utf8').split('\n')
    .some(line => new RegExp(` r-xp \\w+ 00:01 ${ino} `).test(line));
};
const v = process.versions;
const identity = {
  engine: sha(fs.readFileSync('/proc/self/exe')),
  libnode: mapped(nodeFd) ? sha(fs.readFileSync(proc(nodeFd))) : 'unknown',
  abi: [process.version, v.modules, v.napi, v.v8].join('/'),
  artifact: sha(fs.readFileSync(proc(addonFd))),
};

function encode(n) {
  if (typeof n !== 'number') return '?';
  const bytes = Buffer.alloc(8);
  bytes.writeDoubleBE(n);
  return bytes.toString('hex');
}

let jsInvocations = 0;
// Only private, dense test vectors; snapshot before deciding. No object coercion.
function plan(fixture, vectors, enabled = native, ids = identity) {
  const { source, graph } = fixture;
  const compiled = Function(`"use strict";\n${source}\nreturn reply;`)();
  function js(...args) {
    jsInvocations++;
    return compiled(...args);
  }
  const calls = vectors.map(args => [...args]);
  const input = calls.map(args => args.map(encode).join(',') + '\n').join('');
  const decisions = execFileSync(selector, [enabled === true ? 'opt-in' : 'off', graph,
    sha(source), ids.engine, ids.libnode, ids.abi, ids.artifact], { input, encoding: 'utf8' })
    .trimEnd().split('\n');
  assert.equal(decisions.length, calls.length);
  return calls.map((args, i) => ({
    decision: decisions[i],
    reference: () => js(...args),
    run: () => decisions[i] === 'native' ? load().reply(...args) : js(...args),
  }));
}

let addon;
function load() {
  if (!addon) {
    const mod = { exports: {} };
    process.dlopen(mod, proc(addonFd));
    addon = mod.exports;
  }
  return addon;
}

const [fixture, edited, changed] = inputs;
const refusals = {};
function refuse([call], reason) {
  assert.equal(call.decision, reason);
  assert.equal(call.run(), call.reference());
  refusals[reason] = (refusals[reason] || 0) + 1;
  return call.run;
}
const one = [[7, 2]];
const [probe] = plan(fixture, one);
if (native && probe.decision !== 'native') {
  assert.equal(probe.run(), probe.reference());
  assert.equal(addon, undefined);
  console.log(JSON.stringify({ abstained: probe.decision, fallback: 'js', identity }));
  process.exitCode = 1; // A refusal cannot certify the positive placement suite.
  return;
}
refuse(plan(fixture, one, false), 'disabled');
if (native) {
  assert.equal(edited.graph, fixture.graph);
  assert.match(refuse(plan(edited, one), 'source')(), /edited/);
  assert.match(refuse(plan(changed, one), 'shape')(), /count:14/);
  refuse(plan({ ...fixture, graph: '' }, one), 'shape');
  for (const key of Object.keys(identity)) {
    refuse(plan(fixture, one, true, { ...identity, [key]: 'mismatch' }), key);
  }
}
let traps = 0;
const trap = { [Symbol.toPrimitive]() { traps++; throw Error(); } };
const invalid = [[], [1], [1, 2, 3], [10000, 0], [0, 1001],
  ...[trap, '2', null, undefined, true, 1n, Symbol(), [], NaN, Infinity, -Infinity, -1, 1.5]
    .flatMap(n => [[n, 0], [0, n]])];
for (const call of plan(fixture, invalid)) {
  const reason = native ? 'domain' : 'disabled';
  assert.equal(call.decision, reason);
  assert.throws(call.reference, expected => {
    assert.throws(call.run, { name: expected.name, message: expected.message });
    return true;
  });
  refusals[reason] = (refusals[reason] || 0) + 1;
}
assert.equal(traps, 0);
assert.equal(addon, undefined);
assert(!mapped(addonFd));

const turns = Array.from({ length: 650 }, (_, i) => [i, 1000]);
const boundaries = [0, -0, 1, 9, 10, 99, 100, 999, 1000, 9999]
  .flatMap(t => [-0, 0, 1, 10, 999, 1000].map(l => [t, l]));
const batch = plan(fixture, turns.concat(boundaries));
const hashes = batch.map(call => {
  assert.equal(call.decision, native ? 'native' : 'disabled');
  const output = call.run();
  assert.equal(output, call.reference());
  return sha(output);
}).slice(0, turns.length);
assert.equal(new Set(hashes).size, 650);
let stats = null;
if (native) {
  assert(mapped(addonFd));
  assert.equal(JSON.parse(addon.capabilities()).copied_into_v8, true);
  stats = JSON.parse(addon.stats());
  assert.equal(stats.copy_calls, batch.length);
  assert.equal(stats.total_released, batch.length);
  assert.equal(stats.live_box_bytes, 0);
  // Fault after a real native call; the exception must escape unchanged.
  const real = addon;
  const fault = Error('after native');
  addon = { reply(...args) { real.reply(...args); throw fault; } };
  const beforeFault = jsInvocations;
  assert.ok(beforeFault >= batch.length); // All reference calls were observed.
  assert.throws(batch[0].run, e => e === fault);
  assert.equal(jsInvocations, beforeFault, 'JS replay after native dispatch');
  assert.equal(JSON.parse(real.stats()).copy_calls, batch.length + 1);
} else assert.equal(addon, undefined);
console.log(JSON.stringify({ native, identity, source: sha(fixture.source), graph: fixture.graph,
  refusals, boundaries: boundaries.length, statsBeforeFault: stats, faultPropagated: native,
  hashes }, null, 2));
