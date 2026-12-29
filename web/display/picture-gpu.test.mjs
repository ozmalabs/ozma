import test from 'node:test';
import assert from 'node:assert/strict';
import {scheduleVideoFrames} from './picture-gpu.js';

function fixture() {
    let tick, finish;
    const events = [];
    const clock = {
        requestAnimationFrame(fn) { assert.equal(tick, undefined); tick = fn; return 0; },
        cancelAnimationFrame(id) { assert.equal(id, 0); tick = undefined; },
    };
    const pipeline = {
        updateVideo(frame) {
            events.push(`upload ${frame.timestamp}`);
            return new Promise((resolve, reject) => { finish = error => error ? reject(error) : resolve(); });
        },
        render() { return 'texture'; },
        dispose() { events.push('disposed'); },
        stats() { return {}; },
    };
    const stream = scheduleVideoFrames(pipeline, (texture, t) => events.push(`${texture} ${t}`),
        e => events.push(e.message), clock);
    return {
        stream, events,
        send(timestamp) { stream.submit({timestamp, close: () => events.push(`close ${timestamp}`)}); },
        fire() { const fn = tick; tick = undefined; return fn?.(); },
        finish(error) { finish(error); },
    };
}

test('bounded decoder frames retain media timestamps and release superseded frames', async () => {
    const f = fixture();
    f.send(1);
    const first = f.fire();
    f.send(2);
    f.send(3);
    assert.deepEqual(f.stream.stats(), {copying:true, pending:true, replaced:1});
    assert.equal(f.fire(), undefined);
    f.finish();
    await first;
    const next = f.fire();
    f.finish();
    await next;
    f.send(4);
    f.stream.stop();
    f.stream.stop();
    f.send(5);
    assert.equal(f.fire(), undefined);
    assert.deepEqual(f.events, ['upload 1', 'close 2', 'texture 1', 'close 1', 'upload 3',
        'texture 3', 'close 3', 'close 4', 'disposed', 'close 5']);
});

test('stop during a copy suppresses late presentation', async () => {
    const f = fixture();
    f.send(1);
    const first = f.fire();
    f.stream.stop();
    f.finish();
    await first;
    assert.deepEqual(f.events, ['upload 1', 'disposed', 'close 1']);
});

test('copy failure releases both frames and reports once', async () => {
    const f = fixture();
    f.send(1);
    const first = f.fire();
    f.send(2);
    f.finish(new Error('unsupported signal'));
    await first;
    assert.deepEqual(f.events, ['upload 1', 'close 2', 'disposed', 'unsupported signal', 'close 1']);
});
