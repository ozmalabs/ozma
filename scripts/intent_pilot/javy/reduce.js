// Pure fixture control. Host bindings are supplied by the comparison runner.
function apply(input) {
    const {history, batch} = input;
    if (history.channel !== batch.channel || history.tenant !== batch.tenant)
        throw Error('scope');
    const rows = new Map(history.rows.map(row => [row.id, row]));
    let seq = history.seq;
    for (const event of batch.events) {
        if (event.seq !== ++seq) throw Error('sequence');
        const row = event.row;
        if (event.kind === 'delete') {
            if (!rows.delete(event.id)) throw Error('missing');
        } else if (event.kind === 'edit' && rows.get(row.id)?.revision + 1 === row.revision) {
            rows.set(row.id, row);
        } else if (event.kind === 'add' && !rows.has(row.id) && row.revision === 1) {
            rows.set(row.id, row);
        } else throw Error('event');
    }
    return {seq, rows: [...rows.values()]};
}

function evaluate(text) {
    try { return JSON.stringify(apply(JSON.parse(text))); }
    catch { return 'null'; }
}

if (typeof Javy !== 'undefined') {
    const input = new Uint8Array(8192);
    let used = 0;
    while (used < input.length) {
        const n = Javy.IO.readSync(0, input.subarray(used));
        if (!n) break;
        used += n;
    }
    if (used === input.length) throw Error('fixture input too large');
    const result = evaluate(new TextDecoder().decode(input.subarray(0, used)));
    const output = new TextEncoder().encode(result);
    let offset = 0;
    while (offset < output.length) {
        const n = Javy.IO.writeSync(1, output.subarray(offset));
        if (!n) throw Error('output failed');
        offset += n;
    }
} else {
    process.stdout.write(evaluate(require('node:fs').readFileSync(0, 'utf8')));
}
