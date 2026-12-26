import test from 'node:test';
import assert from 'node:assert/strict';
import {openIvf, mediaClock, audioClock, presentationQueue} from './picture-playback.js';

function file(times) {
    const data = Buffer.alloc(32 + times.length * 13);
    data.write('DKIF'); data.writeUInt16LE(32, 6); data.write('AV01', 8);
    data.writeUInt16LE(64, 12); data.writeUInt16LE(32, 14);
    data.writeUInt32LE(24000, 16); data.writeUInt32LE(1001, 20);
    times.forEach((pts, i) => {
        data.writeUInt32LE(1, 32 + i*13);
        data.writeBigUInt64LE(pts, 36 + i*13);
    });
    return new Blob([data]);
}

test('IVF rational timestamps use a relative 64-bit origin', async () => {
    const start = 2n**60n;
    const source = await openIvf(file([start, start+1n, start+2n, start+24000n]));
    const result = [];
    for await (const p of source.packets()) result.push([p.type, p.timestamp]);
    assert.deepEqual(result, [['key',0], ['delta',41708], ['delta',83417], ['delta',1001000000]]);
});

test('malformed, truncated and backwards IVF rejected', async () => {
    await assert.rejects(openIvf(new Blob([new Uint8Array(32)])), /AV01/);
    for (const input of [file([1n,0n]), file([0n,0n]), file([1n]).slice(0,-1)]) {
        const source = await openIvf(input);
        await assert.rejects(async () => { for await (const _ of source.packets()) {} }, RangeError);
    }
});

test('pause freezes time and resume excludes elapsed wall time', () => {
    let now = 10;
    const clock = mediaClock(() => now);
    clock.play(); now += 12; clock.play(); clock.pause(); now += 500;
    assert.equal(clock.time(),12000);
    clock.play(); now += 3;
    assert.equal(clock.time(),15000);
});

test('follow audio, hold early frames and release obsolete frames', () => {
    const audio = {currentTime:0, paused:true};
    const q = presentationQueue(audioClock(audio));
    const closed = [];
    for (const timestamp of [0,40000,80000,120000]) q.push({timestamp, close:()=>closed.push(timestamp)});
    assert.equal(q.take(), null);
    audio.paused = false;
    q.take().close();
    audio.currentTime = 0.039;
    assert.equal(q.take(), null);
    audio.currentTime = 0.095;
    audio.seeking = true;
    assert.equal(q.take(), null);
    audio.seeking = false;
    const frame = q.take();
    assert.equal(frame.timestamp, 80000);
    frame.close();
    assert.deepEqual(q.stats(), {queued:1, dropped:1, maxLateUs:15000});
    q.clear();
    assert.deepEqual(closed, [0,40000,80000,120000]);
});
