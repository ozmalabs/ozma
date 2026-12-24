'use strict';

/*
 * Pure-data intent-pilot stream reducer. No DOM, no Node built-ins, no I/O.
 * Exported as a classic named function so bundlers (for example
 * `esbuild worker.js --bundle --minify`) can compare the plain graph against
 * the minified graph with the same entry point.
 */

var KEY_PATTERN = /^[A-Za-z0-9_.-]{1,32}$/;
var SAFE_MIN = -9007199254740991;
var SAFE_MAX = 9007199254740991;

function initialState() {
    return { seq: 0, rows: new Map() };
}

function errorReply(code) {
    return { ok: false, type: 'error', code: code };
}

function isKey(key) {
    return typeof key === 'string' && KEY_PATTERN.test(key);
}

function isSafeInteger(value) {
    return typeof value === 'number' && Number.isSafeInteger(value) &&
        value >= SAFE_MIN && value <= SAFE_MAX;
}

function checksumOf(rows) {
    var keys = [];
    rows.forEach(function (_row, key) { keys.push(key); });
    keys.sort();
    var hash = 0xcbf29ce484222325n;
    var prime = 0x100000001b3n;
    var mask = 0xffffffffffffffffn;
    for (var i = 0; i < keys.length; i++) {
        var key = keys[i];
        var row = rows.get(key);
        var text = key + ':' + row.value + ':' + row.version + ';';
        for (var j = 0; j < text.length; j++) {
            hash ^= BigInt(text.charCodeAt(j));
            hash = (hash * prime) & mask;
        }
    }
    var hex = hash.toString(16);
    while (hex.length < 16) {
        hex = '0' + hex;
    }
    return hex;
}

function reduce(state, command) {
    if (command === null || typeof command !== 'object' || Array.isArray(command)) {
        return { state: state, reply: errorReply('bad_request'), stop: false };
    }
    var op = command.op;
    if (typeof op !== 'string') {
        return { state: state, reply: errorReply('bad_request'), stop: false };
    }
    if (op === 'ready') {
        return { state: state, reply: { ok: true, type: 'ready', protocol: 1 }, stop: false };
    }
    if (op === 'snapshot') {
        var keys = [];
        state.rows.forEach(function (_row, key) { keys.push(key); });
        keys.sort();
        var items = [];
        for (var i = 0; i < keys.length; i++) {
            var row = state.rows.get(keys[i]);
            items.push({ key: keys[i], value: row.value, version: row.version });
        }
        return {
            state: state,
            reply: {
                ok: true,
                type: 'result',
                op: 'snapshot',
                seq: state.seq,
                count: items.length,
                items: items,
                checksum: checksumOf(state.rows)
            },
            stop: false
        };
    }
    if (op === 'shutdown') {
        return {
            state: state,
            reply: {
                ok: true,
                type: 'shutdown',
                seq: state.seq,
                count: state.rows.size,
                checksum: checksumOf(state.rows)
            },
            stop: true
        };
    }
    if (op !== 'add' && op !== 'set' && op !== 'del' && op !== 'get') {
        return { state: state, reply: errorReply('unknown_op'), stop: false };
    }

    var key = command.key;
    if (!isKey(key)) {
        return { state: state, reply: errorReply('bad_key'), stop: false };
    }

    if (op === 'get') {
        var existing = state.rows.get(key);
        if (existing === undefined) {
            return {
                state: state,
                reply: { ok: true, type: 'result', op: 'get', key: key, exists: false },
                stop: false
            };
        }
        return {
            state: state,
            reply: {
                ok: true,
                type: 'result',
                op: 'get',
                key: key,
                exists: true,
                value: existing.value,
                version: existing.version
            },
            stop: false
        };
    }

    var seq = command.seq;
    if (!isSafeInteger(seq)) {
        return { state: state, reply: errorReply('bad_seq'), stop: false };
    }

    if (op === 'add' || op === 'set') {
        var value = command.value;
        if (!isSafeInteger(value)) {
            return { state: state, reply: errorReply('bad_value'), stop: false };
        }
    }

    if (seq !== state.seq + 1) {
        return { state: state, reply: errorReply('seq_mismatch'), stop: false };
    }

    if (op === 'add') {
        if (state.rows.has(key)) {
            return { state: state, reply: errorReply('key_exists'), stop: false };
        }
        state.rows.set(key, { value: value, version: 1 });
        state.seq = seq;
        return {
            state: state,
            reply: {
                ok: true,
                type: 'result',
                op: 'add',
                key: key,
                seq: seq,
                value: value,
                version: 1,
                count: state.rows.size
            },
            stop: false
        };
    }

    if (op === 'set') {
        var current = state.rows.get(key);
        if (current === undefined) {
            return { state: state, reply: errorReply('key_missing'), stop: false };
        }
        var nextVersion = current.version + 1;
        state.rows.set(key, { value: value, version: nextVersion });
        state.seq = seq;
        return {
            state: state,
            reply: {
                ok: true,
                type: 'result',
                op: 'set',
                key: key,
                seq: seq,
                value: value,
                version: nextVersion,
                count: state.rows.size
            },
            stop: false
        };
    }

    // op === 'del'
    var doomed = state.rows.get(key);
    if (doomed === undefined) {
        return { state: state, reply: errorReply('key_missing'), stop: false };
    }
    var deletedVersion = doomed.version;
    state.rows.delete(key);
    state.seq = seq;
    return {
        state: state,
        reply: {
            ok: true,
            type: 'result',
            op: 'del',
            key: key,
            seq: seq,
            deleted_version: deletedVersion,
            count: state.rows.size
        },
        stop: false
    };
}

module.exports = {
    reduce: reduce,
    initialState: initialState,
    checksumOf: checksumOf
};
