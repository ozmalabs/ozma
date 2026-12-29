// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';

const source = await readFile(new URL('../src/mic_worker.js', import.meta.url), 'utf8');
const collect = source.slice(source.indexOf('function collectMic()'), source.indexOf('function encodeMic()'));

function capture(limit) {
    let Processor, now;
    const packets = [], warnings = [];
    Function('AudioWorkletProcessor', 'registerProcessor', 'Date', `${collect}\ncollectMic()`)(
        class { port = {postMessage: message => warnings.push(message)}; },
        (_, ctor) => { Processor = ctor; }, {now: () => now});
    const node = new Processor();
    const link = {postMessage: (message, transfer) => packets.push(structuredClone(message, {transfer}))};
    node.port.onmessage({data:{link, limit, capture:true, isolation:true}});
    return {packets, warnings, credit: () => link.onmessage({data:1}),
        render(time, ...channels) {
            now = time;
            assert.equal(node.process([channels]), true);
        }};
}

test('128-frame stereo quanta keep planar order and the first capture time across a split', () => {
    const {render, packets, warnings} = capture(2);
    const left = Float32Array.from({length:1920}, (_, i) => i + 1);
    const right = left.map(x => -x);
    for (let i = 0; i < left.length; i += 128) {
        render(Math.floor(i / 48), left.subarray(i, i+128), right.subarray(i, i+128));
    }
    assert.deepEqual(packets.map(p => [p.timestamp, p.capturedAt, p.readyAt, p.depth]),
        [[0, 0, 18, 1], [20000, 18, 37, 2]]);
    for (const [i, {samples}] of packets.entries()) {
        assert.deepEqual(samples.subarray(0, 960), left.subarray(i*960, (i+1)*960));
        assert.deepEqual(samples.subarray(960), right.subarray(i*960, (i+1)*960));
    }
    assert.deepEqual(warnings, [{pressure:true, depth:2, age:19}]);
});

test('large mono quantum exhausts credit and preserves the next partial block after loss', () => {
    const {render, packets, credit} = capture(1);
    render(1);
    render(10, Float32Array.from({length:2048}, (_, i) => i));
    assert.equal(packets.length, 2);
    assert.deepEqual(packets[1], {loss:1});
    credit();
    render(30, Float32Array.from({length:832}, (_, i) => i + 2048));
    const {samples, timestamp, capturedAt, dropped} = packets[2];
    assert.deepEqual([timestamp, capturedAt, dropped], [40000, 10, 0]);
    assert.deepEqual(samples, Float32Array.from({length:1920}, (_, i) => 1920 + i % 960));
});
