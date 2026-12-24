#!/usr/bin/env node
'use strict';

// Resident intent-pilot workload worker. Node built-ins only.
// Protocol: one JSON object per line on stdin, one JSON object per line on stdout.

var fs = require('node:fs');
var reducer = require('./reducer.js');
var reduce = reducer.reduce;
var initialState = reducer.initialState;

function writeLine(text) {
    var data = Buffer.from(text + '\n', 'utf8');
    var offset = 0;
    while (offset < data.length) {
        offset += fs.writeSync(1, data, offset, data.length - offset);
    }
}

function handleLine(state, rawLine) {
    var line = rawLine.trim();
    if (line === '') {
        writeLine(JSON.stringify({ ok: false, type: 'error', code: 'empty_line' }));
        return { state: state, stop: false };
    }
    var command;
    try {
        command = JSON.parse(line);
    } catch (_error) {
        writeLine(JSON.stringify({ ok: false, type: 'error', code: 'bad_json' }));
        return { state: state, stop: false };
    }
    var outcome = reduce(state, command);
    writeLine(JSON.stringify(outcome.reply));
    return { state: outcome.state, stop: outcome.stop };
}

function main() {
    var state = initialState();
    writeLine(JSON.stringify({ ok: true, type: 'ready', protocol: 1 }));

    var pending = '';
    var stopped = false;

    process.stdin.setEncoding('utf8');
    process.stdin.on('data', function (chunk) {
        if (stopped) {
            return;
        }
        pending += chunk;
        var newline = pending.indexOf('\n');
        while (newline !== -1) {
            var line = pending.slice(0, newline);
            pending = pending.slice(newline + 1);
            if (line.charCodeAt(line.length - 1) === 13) {
                line = line.slice(0, -1);
            }
            var result = handleLine(state, line);
            state = result.state;
            if (result.stop) {
                stopped = true;
                pending = '';
                process.exit(0);
            }
            newline = pending.indexOf('\n');
        }
    });
    process.stdin.on('end', function () {
        if (stopped) {
            return;
        }
        if (pending.length > 0) {
            var line = pending;
            if (line.charCodeAt(line.length - 1) === 13) {
                line = line.slice(0, -1);
            }
            handleLine(state, line);
        }
        process.exit(0);
    });
    process.stdin.resume();
}

main();
