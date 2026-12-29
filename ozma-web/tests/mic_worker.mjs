// SPDX-License-Identifier: AGPL-3.0-only
// node --test ozma-web/tests/mic_worker.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {resolveObjectURL} from 'node:buffer';
import {Worker as Thread} from 'node:worker_threads';
import {setTimeout as delay} from 'node:timers/promises';

const src = await readFile(new URL('../src/mic_worker.js', import.meta.url));
const {startMicWorker} = await import('data:text/javascript;base64,' + src.toString('base64'));

// Execute the production Blob in another isolate with real transferable ports
// and streams. Stub the Web Audio graph and substitute a deterministic codec.
globalThis.Worker = class {
    constructor(url, {name}) {
        this.thread = resolveObjectURL(url).text().then(code => {
            const thread = new Thread(`
                const {parentPort} = require('node:worker_threads');
                global.self = global;
                self.postMessage = (...args) => parentPort.postMessage(...args);
                parentPort.on('message', data => self.onmessage({data}));
                // Echo all writes via the two readable streams. Reject a
                // mismatched URL, certificate or transport option.
                class WebTransport {
                    constructor(url, options) {
                        const [hash] = options.serverCertificateHashes;
                        if (url !== 'https://session/offer' || hash.algorithm !== 'sha-256' ||
                            hash.value.length !== 32 || hash.value[0] !== 123 ||
                            !options.requireUnreliable || options.allowPooling !== false) throw Error('Denied');
                        this.closed = new Promise(() => {});
                        this.ready = Promise.resolve();
                        this.datagrams = new TransformStream({async transform(packet, controller) {
                            controller.enqueue(packet);
                            if (packet[0] === 99) await new Promise(resolve => setTimeout(resolve, 80));
                        }});
                        this.datagrams.maxDatagramSize = 1200;
                    }
                    createBidirectionalStream() { return new TransformStream(); }
                    close() {}
                }
                class AudioData { close() {} }
                class AudioEncoder {
                    constructor({output}) { this.output = output; this.n = 0; }
                    configure(config) { this.delay = config.encodeDelay; }
                    encode() {
                        const n = ++this.n;
                        const emit = () => this.output({byteLength:2, copyTo:b => b.set([42, n])});
                        if (this.delay) setTimeout(emit, this.delay);
                        else emit();
                    }
                    close() {}
                }
                ${code}`, {eval:true});
            thread.on('message', data => {
                if (name === 'ozma-transport' && data.chunk) assert.ok(data.chunk instanceof Uint8Array);
                if (data.delivery && holdReport) holdReport(() => this.onmessage?.({data}));
                else if (data.write && holdWrite) holdWrite(() => this.onmessage?.({data}));
                else this.onmessage?.({data});
            });
            thread.on('error', error => this.onerror?.(error));
            return thread;
        });
    }
    postMessage(...args) { this.thread.then(t => t.postMessage(...args)); }
    terminate() { this.thread.then(t => t.terminate()); }
};
let link, holdWrite, holdReport, workletConfig;
globalThis.AudioWorkletNode = class {
    port = {postMessage:m => { workletConfig = m; link = m.link; link.onmessage = () => {}; }, close:() => link.close()};
    connect() {}
    disconnect() {}
};
const source = {context:{sampleRate:48000, audioWorklet:{async addModule() {}}},
    connect() {}, disconnect() {}};
function frame(age = 0) {
    const capturedAt = Date.now() - age;
    link.postMessage({samples:new Float32Array(1920), timestamp:0, dropped:0, depth:1,
        capturedAt, readyAt:capturedAt + Math.min(age, 18)});
}
async function until(condition) {
    for (let i = 0; i < 150 && !condition(); i++) await delay(10);
    assert.ok(condition());
}

const transportSrc = await readFile(new URL('../src/transport_worker.js', import.meta.url));
const {openTransport, workerRequested} = await import('data:text/javascript;base64,' + transportSrc.toString('base64'));

test('dedicated transport requires strict opt-in and rejects wrong pin', async () => {
    assert.equal(workerRequested(), false);
    globalThis.ozmaWorkerTransport = 1;
    assert.equal(workerRequested(), false);
    globalThis.ozmaWorkerTransport = true;
    assert.equal(workerRequested(), true);
    delete globalThis.ozmaWorkerTransport;
    await assert.rejects(openTransport('https://session/offer', new Uint8Array(32)), /connection failed/);
});

test('revocation cuts off an in-flight camera batch and invalidates the old port', {timeout:4000}, async t => {
    const bridge = await openTransport('https://session/offer', new Uint8Array(32).fill(123));
    t.after(() => bridge.close(0, 'normal'));
    const port = bridge.microphone(7,2).take();
    t.after(() => port.close());
    const batch = assert.rejects(bridge.send([Uint8Array.of(99,1), Uint8Array.of(99,2)], true));
    assert.deepEqual([...(await bridge.receive()).chunk], [99,1]);
    bridge.revoke();
    await batch;
    port.postMessage({bytes:Uint8Array.of(42), due:Date.now() + 1000});
    await bridge.send([Uint8Array.of(8,3)], true);
    assert.deepEqual([...(await bridge.receive()).chunk], [8,3]);
    const stats = {};
    bridge.snapshot(stats);
    assert.equal(stats.workerTransportCameraFragments, 2);
    assert.equal(stats.workerTransportMicPackets, 0);
});

test('session Worker owns reliable and camera writes and receives Opus over private port', {timeout:4000}, async t => {
    const bridge = await openTransport('https://session/offer', new Uint8Array(32).fill(123));
    t.after(() => bridge.close(0, 'normal'));
    assert.equal(bridge.limit, 1200);
    bridge.reliable(Uint8Array.of(1,0,0,0,1,42));
    const hello = await bridge.receive();
    assert.equal(hello.datagram, false);
    assert.deepEqual([...hello.chunk], [1,0,0,0,1,42]);
    await bridge.send([Uint8Array.of(8,1), Uint8Array.of(8,2)], true);
    for (const index of [1,2]) assert.deepEqual([...(await bridge.receive()).chunk], [8,index]);
    const stale = bridge.microphone(7,2);
    bridge.revoke();
    assert.throws(() => stale.take(), /revoked/);
    let relayed = 0, delivered = 0;
    const mic = await startMicWorker({sampleRate:48000,numberOfChannels:2}, () => relayed++, () => {},
        3, source, source, 7, n => delivered += n, () => relayed++, bridge.microphone(7,2));
    t.after(() => mic.stop());
    frame();
    const opus = await bridge.receive();
    assert.equal(opus.datagram, true);
    assert.deepEqual([...opus.chunk], [7,42,1]);
    await until(() => delivered === 1);
    assert.equal(relayed, 0);
    mic.stop();
    const stats = {};
    bridge.snapshot(stats);
    assert.deepEqual(stats, {workerTransportActive:true, workerTransportMicPackets:1,
        workerTransportCameraFragments:2, workerTransportErrors:0});
    const port = bridge.microphone(9,1).take();
    t.after(() => port.close());
    const reply = bytes => new Promise(resolve => {
        port.onmessage = event => resolve(event.data);
        port.postMessage({bytes, due:0});
    });
    assert.ok((await reply(Uint8Array.of(1,2))).error);
    assert.equal((await reply(Uint8Array.of(1))).accepted, false);
    const waiting = bridge.receive();
    bridge.close(0,'normal');
    assert.equal(await waiting, null);
    assert.equal(await bridge.receive(), null);
    await assert.rejects(bridge.send([Uint8Array.of(8,3)], true));
    bridge.snapshot(stats);
    assert.equal(stats.workerTransportActive, false);
});

test('direct stream bounds pressure, expires queued packets and aborts on stop', async t => {
    let release, aborted = false, sent = 0, drops = 0, expired = 0, peak = 0, relayed = 0;
    const packets = [];
    const stream = new WritableStream({
        write(bytes) {
            packets.push([...bytes]);
            if (packets.length === 1) return new Promise(resolve => { release = resolve; });
        },
        abort() { aborted = true; },
    });
    globalThis.ozmaMicWritable = channel => { assert.equal(channel, 17); return stream; };
    const worker = await startMicWorker({numberOfChannels:2}, () => relayed++,
        (_, __, n) => drops += n, 4, source, source, 17,
        (n, bytes, late, depth) => {
            assert.equal(bytes, n * 2);
            sent += n; expired += late; peak = Math.max(peak, depth);
        });
    t.after(() => worker.stop());
    frame();
    await until(() => !!release);
    for (let i = 0; i < 12; i++) frame();
    await until(() => expired > 0 && drops > 0);
    assert.equal(peak, 4);
    release();
    await until(() => sent + expired + drops === 13);
    frame();
    await until(() => packets.at(-1)[1] === 14);
    assert.deepEqual(packets[0], [42, 1]);
    assert.equal(relayed, 0);
    worker.stop();
    await until(() => aborted);
});

test('sink failure reports once and returns control to local encoder', async t => {
    let failures = 0, errors = 0;
    globalThis.ozmaMicWritable = () => new WritableStream({write() { throw Error('sink failed'); }});
    const worker = await startMicWorker({numberOfChannels:2}, assert.fail,
        (...args) => failures += Number(args[6]), 4, source, source, 17,
        (...args) => errors += Number(args[4]));
    t.after(() => worker.stop());
    frame();
    await until(() => failures === 1);
    assert.equal(errors, 1);
    assert.equal(worker.submit(), -1);
});

test('without hook existing default and deadline relay remain available', async t => {
    delete globalThis.ozmaMicWritable;
    assert.equal(await startMicWorker(), null);
    globalThis.ozmaAudioDeadlines = true;
    t.after(() => delete globalThis.ozmaAudioDeadlines);
    const packets = [];
    const worker = await startMicWorker({numberOfChannels:2}, b => packets.push([...b]),
        () => {}, 4, source, source, 17, assert.fail);
    t.after(() => worker.stop());
    frame();
    await until(() => packets.length);
    assert.deepEqual(packets, [[42, 1]]);
});

async function sessionWorker(t, send, limit = 4) {
    globalThis.ozmaDirectMic = true;
    globalThis.ozmaMicWritable = assert.fail;
    const stats = {sent:0, expired:0, drops:0, peak:0, failures:0, errors:0};
    t.after(() => {
        delete globalThis.ozmaDirectMic;
        delete globalThis.ozmaMicWritable;
        holdWrite = null;
    });
    const worker = await startMicWorker({numberOfChannels:2}, assert.fail,
        (_, __, drops, ___, age, late, failed) => {
            stats.drops += drops;
            stats.failures += Number(failed);
        }, limit, source, source, 73, (sent, bytes, expired, peak, error) => {
            assert.equal(bytes, sent * 2);
            stats.sent += sent;
            stats.expired += expired;
            stats.peak = Math.max(stats.peak, peak);
            stats.errors += Number(error);
        }, send);
    t.after(() => worker.stop());
    return {worker, stats};
}

test('session sink requires strict opt-in', async t => {
    globalThis.ozmaDirectMic = 1;
    t.after(() => delete globalThis.ozmaDirectMic);
    assert.equal(await startMicWorker({}, assert.fail, assert.fail, 4, source, source, 73, assert.fail, assert.fail), null);
});

test('session sink waits for write completion, bounds queue and discards pending work on stop', async t => {
    const packets = [];
    let release;
    const {worker, stats} = await sessionWorker(t, bytes => {
        packets.push([...bytes]);
        return new Promise(resolve => { release = resolve; });
    });
    for (let i = 0; i < 10; i++) frame();
    await until(() => stats.expired === 3 && stats.drops === 6);
    assert.equal(stats.peak, 4);
    assert.equal(stats.sent, 0);
    assert.deepEqual(packets, [[42, 1]]);
    release();
    await until(() => stats.sent === 1);
    frame(); frame();
    await until(() => packets.length === 2);
    worker.stop();
    release();
    await delay(50);
    assert.deepEqual(packets, [[42, 1], [42, 11]]);
    assert.equal(stats.sent, 1);
});

test('session sink rechecks deadline after main stalls', async t => {
    let resume;
    holdWrite = fn => { resume = fn; };
    const packets = [];
    const {stats} = await sessionWorker(t, bytes => packets.push([...bytes]));
    frame();
    await until(() => !!resume);
    await delay(120);
    holdWrite = null;
    resume();
    await until(() => stats.expired === 1);
    frame();
    await until(() => stats.sent === 1);
    assert.deepEqual(packets, [[42, 2]]);
});

test('session rejection reports one write error and falls back without retrying', async t => {
    let calls = 0;
    const {worker, stats} = await sessionWorker(t, async () => { calls++; throw Error('closed'); });
    frame();
    await until(() => stats.failures === 1);
    assert.equal(stats.errors, 1);
    assert.equal(stats.sent, 0);
    assert.equal(calls, 1);
    assert.equal(worker.submit(), -1);
});

async function timedMic(t, encodeDelay = 0, opt = true, channel = 7) {
    globalThis.ozmaCaptureDeadline = opt;
    t.after(() => delete globalThis.ozmaCaptureDeadline);
    const bridge = await openTransport('https://session/offer', new Uint8Array(32).fill(123));
    t.after(() => bridge.close(0, 'normal'));
    const stats = {sent:0, expired:0, pcm:0, samples:0, total:0, max:0, pressure:[]};
    stats.stages = Array.from({length:7}, () => ({samples:0,total:0,max:0}));
    const mic = await startMicWorker({numberOfChannels:2, encodeDelay}, assert.fail,
        (pcm, depth, drops, peak, age, late, failed) => {
            assert.equal(failed || late || !!drops, false);
            stats.pcm += pcm;
        }, 3, source, source, 7, (sent, size, expired) => {
            stats.sent += sent;
            stats.expired += expired;
        }, assert.fail, bridge.microphone(channel,2), (count, total, max, stages) => {
            if (stages) {
                assert.equal(stages.length, 21);
                stats.stages.forEach((stage, i) => {
                    stage.samples += stages[3*i];
                    stage.total += stages[3*i+1];
                    stage.max = Math.max(stage.max, stages[3*i+2]);
                });
            }
            stats.samples += count;
            stats.total += total;
            stats.max = Math.max(stats.max, max);
        }, (...args) => stats.pressure.push(args));
    t.after(() => mic.stop());
    return {bridge, stats};
}

test('capture timing requires boolean true', async t => {
    globalThis.ozmaAudioIsolation = 1;
    t.after(() => delete globalThis.ozmaAudioIsolation);
    assert.equal(workerRequested(), false);
    const {stats} = await timedMic(t, 0, 1);
    frame(200);
    await until(() => stats.sent === 1);
    assert.equal(stats.samples, 0);
    assert.ok(stats.stages.every(stage => !stage.samples));
    assert.equal(stats.pressure.length, 0);
});

test('isolated stages separate admission from completion even across the deadline', async t => {
    globalThis.ozmaAudioIsolation = true;
    t.after(() => delete globalThis.ozmaAudioIsolation);
    const {stats} = await timedMic(t, 12, false, 99);
    frame(150);
    frame(30);
    await until(() => stats.sent === 1);
    assert.equal(stats.expired, 1);
    assert.deepEqual(stats.stages.map(s => s.samples), [2,2,1,1,1,1,1]);
    const [capture, pcm, encode, queue, admission, write, complete] = stats.stages;
    assert.equal(capture.total, 36);
    assert.ok(pcm.max >= 132 && encode.max >= 10);
    assert.ok(write.max >= 75 && complete.max >= 115);
    assert.ok(Math.abs(complete.total - (capture.total + pcm.total - pcm.max - capture.max +
        encode.total + queue.total + admission.total + write.total)) < 1);
});

test('isolation signals ingress pressure before codec output and retains capture deadline', async t => {
    globalThis.ozmaAudioIsolation = true;
    t.after(() => delete globalThis.ozmaAudioIsolation);
    assert.equal(workerRequested(), true);
    const {stats} = await timedMic(t, 120, false);
    frame(45);
    await until(() => stats.pressure.length > 0);
    const [worklet, depth, age] = stats.pressure[0];
    assert.equal(worklet, false);
    assert.equal(depth, 1);
    assert.ok(age >= 45);
    assert.equal(stats.samples, 0);
    await until(() => stats.expired === 1);
    assert.equal(stats.sent, 0);
});

test('waiting mic takes the next datagram before camera resumes', async t => {
    globalThis.ozmaAudioIsolation = true;
    t.after(() => delete globalThis.ozmaAudioIsolation);
    const bridge = await openTransport('https://session/offer', new Uint8Array(32).fill(123));
    t.after(() => bridge.close(0, 'normal'));
    const port = bridge.microphone(7,2).take();
    t.after(() => port.close());
    const busy = bridge.send([Uint8Array.of(99), Uint8Array.of(88)], true);
    assert.deepEqual([...(await bridge.receive()).chunk], [99]);
    port.postMessage({bytes:Uint8Array.of(42), due:performance.timeOrigin + performance.now() + 500});
    await busy;
    assert.deepEqual([...(await bridge.receive()).chunk], [7,42]);
    assert.deepEqual([...(await bridge.receive()).chunk], [88]);
});

test('blocked page gets one outstanding report then aggregated ages including queued expiry', async t => {
    globalThis.ozmaAudioIsolation = true;
    t.after(() => delete globalThis.ozmaAudioIsolation);
    const {bridge, stats} = await timedMic(t);
    const reports = [];
    holdReport = deliver => reports.push(deliver);
    t.after(() => { holdReport = null; });
    const busy = bridge.send([Uint8Array.of(99,1)], true);
    await bridge.receive();
    frame(60);
    frame(50);
    frame(40);
    await busy;
    await until(() => reports.length > 0);
    assert.equal(reports.length, 1);
    holdReport = null;
    reports[0]();
    await until(() => stats.samples === 3);
    assert.equal(stats.expired, 3);
    assert.ok(stats.total >= 300 && stats.max >= 100);
    assert.deepEqual(stats.stages.map(s => s.samples), [3,3,3,3,1,0,0]);
});

test('capture budget includes ingress, codec delay and transport readiness', {timeout:4000}, async t => {
    const {bridge, stats} = await timedMic(t, 25);
    frame(150); // expired on ingress, no encode
    frame(85); // expires during encode
    frame(15);
    await until(() => stats.samples === 3);
    assert.equal(stats.sent, 1);
    assert.equal(stats.expired, 2);
    assert.ok(stats.total >= 290 && stats.max >= 148);
    assert.deepEqual([...(await bridge.receive()).chunk], [7,42,2]);
    const busy = bridge.send([Uint8Array.of(99,1)], true);
    assert.deepEqual([...(await bridge.receive()).chunk], [99,1]);
    frame(45);
    await busy;
    await until(() => stats.samples === 4);
    assert.equal(stats.expired, 3);
    assert.equal(stats.sent, 1);
});

test('worklet credit exhaustion reports trailing PCM losses even without another frame', async t => {
    globalThis.ozmaAudioIsolation = true;
    t.after(() => delete globalThis.ozmaAudioIsolation);
    let Processor;
    source.context.audioWorklet.addModule = async url => {
        const code = await resolveObjectURL(url).text();
        Function('AudioWorkletProcessor', 'registerProcessor', code)(class { port = {}; },
            (_, ctor) => { Processor = ctor; });
    };
    t.after(() => { source.context.audioWorklet.addModule = async () => {}; });
    const {stats} = await timedMic(t, 120);
    const node = new Processor();
    const warnings = [];
    node.port.postMessage = data => warnings.push(data);
    node.port.onmessage({data:workletConfig});
    const input = [[new Float32Array(960)]];
    for (let i = 0; i < 10; i++) node.process(input);
    assert.equal(warnings.length, 1);
    assert.equal(warnings[0].depth, 2);
    node.port.onmessage({data:{pressureAck:true}});
    await until(() => stats.pcm === 7 && node.credits === 2);
    node.process(input);
    node.process(input);
    assert.equal(node.credits, 0);
    assert.equal(warnings.length, 2);
    await until(() => stats.expired === 5 && node.credits === 3);
    assert.equal(stats.samples, 5);
    assert.deepEqual(stats.stages.map(s => s.samples), [5,5,5,0,0,0,0]);
    assert.equal(stats.pcm + stats.expired, 12);
});
