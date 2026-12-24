'use strict';
// Pure, DOM-free edit/delete/add reducer. Shared logic for the JS runner and
// the in-process comparison. No I/O or host objects are used here.

function parse(input) {
  const rows = [];
  const batches = [];
  let current = null;
  for (const raw of input.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === '' || line.startsWith('#')) continue;
    const t = line.split(/\s+/);
    if (t[0] === 'ROW') {
      if (t.length !== 4) throw new Error('bad ROW: ' + line);
      rows.push({ id: Number(t[1]), rev: Number(t[2]), text: t[3] });
    } else if (t[0] === 'BATCH') {
      if (t.length !== 2) throw new Error('bad BATCH: ' + line);
      current = { label: t[1], events: [] };
      batches.push(current);
    } else if (t[0] === 'EDIT' || t[0] === 'DELETE' || t[0] === 'ADD') {
      if (current === null) throw new Error('event before BATCH: ' + line);
      if (t[0] === 'DELETE') {
        if (t.length !== 3) throw new Error('bad DELETE: ' + line);
        current.events.push({ kind: 'DELETE', seq: Number(t[1]), id: Number(t[2]) });
      } else {
        if (t.length !== 5) throw new Error('bad ' + t[0] + ': ' + line);
        current.events.push({
          kind: t[0], seq: Number(t[1]), id: Number(t[2]),
          rev: Number(t[3]), text: t[4],
        });
      }
    } else {
      throw new Error('unknown line: ' + line);
    }
  }
  return { rows, batches };
}

function reduce(input) {
  const { rows: initial, batches } = parse(input);
  const out = [];
  for (const batch of batches) {
    const rows = initial.map((r) => ({ ...r }));
    let applied = 0;
    let ignored = 0;
    for (const ev of batch.events) {
      const i = rows.findIndex((r) => r.id === ev.id);
      if (ev.kind === 'EDIT') {
        if (i < 0) { ignored++; continue; }
        rows[i].rev = ev.rev;
        rows[i].text = ev.text;
      } else if (ev.kind === 'DELETE') {
        if (i < 0) { ignored++; continue; }
        rows.splice(i, 1);
      } else {
        if (i >= 0) { ignored++; continue; }
        rows.push({ id: ev.id, rev: ev.rev, text: ev.text });
      }
      applied++;
    }
    const state = rows.length === 0
      ? '-'
      : rows.map((r) => `${r.id}:${r.rev}:${r.text}`).join(';');
    out.push(`BATCH ${batch.label} rows=${rows.length} applied=${applied} ignored=${ignored} state=${state}`);
  }
  return out.join('\n') + (out.length ? '\n' : '');
}

if (typeof Javy === 'undefined') {
  module.exports = { parse, reduce };
} else {
  const input = new Uint8Array(8192);
  let used = 0;
  while (used < input.length) {
    const read = Javy.IO.readSync(0, input.subarray(used));
    if (!read) break;
    used += read;
  }
  if (used === input.length) throw Error('input too large');
  const text = new TextDecoder().decode(input.subarray(0, used));
  const output = new TextEncoder().encode(reduce(text));
  let sent = 0;
  while (sent < output.length) {
    const count = Javy.IO.writeSync(1, output.subarray(sent));
    if (!count) throw Error('output failed');
    sent += count;
  }
}
