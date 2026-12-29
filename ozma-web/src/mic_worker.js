// SPDX-License-Identifier: AGPL-3.0-only

// Runs in a dedicated Worker. Keep this function self-contained: only its
// source and the WebCodecs configuration are sent to the Worker.
function collectMic() {
    class Capture extends AudioWorkletProcessor {
        constructor() {
            super();
            this.port.onmessage = ({data}) => {
                if (data.pressureAck) { this.warning = false; return; }
                this.isolation = data.isolation;
                this.link = data.link;
                this.capture = data.capture;
                this.credits = this.limit = data.limit;
                this.link.onmessage = ({data}) => {
                    if (data === 1) this.credits++;
                    else { this.reporting = false; this.reportLoss(); }
                };
            };
            this.block = new Float32Array(1920);
            this.offset = this.timestamp = this.dropped = 0;
        }
        reportLoss() {
            if (!this.dropped || this.reporting) return;
            this.reporting = true;
            this.link.postMessage({loss:this.dropped});
            this.dropped = 0;
        }
        process([input]) {
            if (!this.link || !input.length) return true;
            const left = input[0], right = input[1] ?? left;
            for (let i = 0; i < left.length;) {
                // AudioWorkletGlobalScope lacks performance in some browsers.
                if (this.capture && !this.offset) this.capturedAt = Date.now();
                // Copy whole render quanta directly on the audio thread. Only
                // create views when a quantum straddles a 20 ms boundary.
                const end = Math.min(left.length, i + 960 - this.offset);
                const whole = i === 0 && end === left.length;
                this.block.set(whole ? left : left.subarray(i, end), this.offset);
                this.block.set(whole ? right : right.subarray(i, end), 960 + this.offset);
                this.offset += end - i;
                i = end;
                if (this.offset !== 960) continue;
                const readyAt = this.isolation ? Date.now() : undefined;
                if (this.isolation && !this.warning) {
                    const age = readyAt - this.capturedAt;
                    const depth = this.limit - this.credits + 1;
                    if (depth > 1 || age >= 32) {
                        this.warning = true;
                        this.port.postMessage({pressure:true, depth, age});
                    }
                }
                if (this.credits > 0) {
                    this.credits--;
                    this.link.postMessage({samples:this.block,timestamp:this.timestamp,dropped:this.dropped,
                        capturedAt:this.capturedAt, readyAt, depth:this.limit - this.credits},[this.block.buffer]);
                    this.dropped = 0;
                    this.block = new Float32Array(1920);
                } else {
                    this.dropped++;
                    if (this.capture) this.reportLoss();
                }
                this.timestamp += 20000;
                this.offset = 0;
            }
            return true;
        }
    }
    registerProcessor('ozma-pcm', Capture);
}

function encodeMic() {
    let encoder, config, link, packetLimit = 0, outstanding = 0, encoding = 0;
    let dropped = 0, depth = 0, packetDrops = 0, failed = false;
    let writer, deadlineMs, expiry, settle, writing = false, reporting = false;
    const queue = [];
    // Opus emits one packet per 20 ms input in order. Keep capture times
    // separately: codec timestamps can include encoder lookahead.
    const captures = [];
    let capture, samplesCount = 0, total = 0, max = 0;
    let isolation, warning = false;
    // Fixed count/sum/max triples in stats.rs MIC_STAGES order. No packet
    // history or separate message credit, even if the page stops responding.
    let stages;
    function stage(index, ms) {
        if (!Number.isFinite(ms) || ms < 0) return;
        const i = index * 3;
        stages[i]++;
        stages[i+1] += ms;
        stages[i+2] = Math.max(stages[i+2], ms);
    }
    function warn(depth, age) {
        if (!isolation || warning || (depth <= 1 && age < 35)) return;
        warning = true;
        self.postMessage({pressure:true, depth, age});
    }
    function observe(due, now) {
        if (!capture) return;
        const age = Math.max(0, now - due + deadlineMs);
        samplesCount++;
        total += age;
        max = Math.max(max, age);
    }
    let sent = 0, size = 0, expired = 0, peak = 0;
    // At most one unacknowledged telemetry message, even if main is blocked.
    function progress() {
        if (failed || reporting) return;
        reporting = true;
        self.postMessage({delivery:true, sent, size, expired, peak, encoding, writing, ...counters()});
        stages?.fill(0);
        sent = size = expired = peak = 0;
    }
    function prune() {
        clearTimeout(expiry);
        const now = performance.now();
        while (queue.length && queue[0].due <= now) {
            const packet = queue.shift();
            if (stages) stage(3, now - packet.encodedAt);
            observe(packet.due, now);
            expired++;
        }
        if (queue.length) expiry = setTimeout(() => { prune(); progress(); }, queue[0].due - now);
    }
    async function pump() {
        if (writing || failed) return;
        try {
            while (!failed && queue.length) {
                prune();
                if (!queue.length) break;
                writing = true;
                const {bytes, due, encodedAt} = queue.shift();
                const length = bytes.length;
                prune();
                const accepted = await writer.write(bytes, due, encodedAt);
                writing = false;
                if (failed) return;
                if (accepted === false) expired++;
                else { sent++; size += length; }
                progress();
            }
        } catch (error) { fail(error, true); }
    }
    async function shutdown() {
        failed = true;
        clearTimeout(expiry);
        queue.length = 0;
        link?.close();
        if (encoder && encoder.state !== 'closed') encoder.close();
        if (writer?.abort) {
            try { await writer.abort(); } catch {} finally { writer.releaseLock(); }
        }
        self.postMessage('stopped');
    }
    function counters() {
        const report = {dropped, depth, packetDrops, samplesCount, total, max, stages};
        samplesCount = total = max = 0;
        dropped = depth = packetDrops = 0;
        return report;
    }
    function fail(error, writeError = false) {
        if (failed) return;
        failed = true;
        self.postMessage({error:String(error) || 'Mic failure', encoding, writeError,
            lost:queue.length + Number(writing), sent, size, expired, peak, ...counters()});
    }
    self.onmessageerror = fail;
    self.onmessage = ({data}) => {
        if (data.stop) { shutdown(); return; }
        if (failed) return;
        try {
            if (!encoder) {
                config = data;
                encoder = new AudioEncoder({
                    error: fail,
                    output(chunk) {
                        if (failed) return;
                        try {
                            const now = performance.now();
                            const input = capture ? captures.shift() : now;
                            const due = (stages ? input.start : input) + deadlineMs;
                            if (stages) stage(2, now - input.received);
                            if (isolation) warn(queue.length + Number(writing) + 1, now - due + deadlineMs);
                            if (packetLimit) {
                                if (!encoding) throw new Error('Unexpected Opus output');
                                // PCM ownership ends here, even if main has stalled.
                                if (!capture || encoding >= packetLimit) link.postMessage(1);
                                if (writer) prune();
                                if (capture && due <= now) {
                                    encoding--;
                                    expired++;
                                    observe(due, now);
                                    progress();
                                    return;
                                }
                                if ((writer ? queue.length + Number(writing) : outstanding) >= packetLimit) {
                                    encoding--;
                                    packetDrops++;
                                    if (writer) progress();
                                    return;
                                }
                            }
                            const bytes = new Uint8Array(chunk.byteLength);
                            chunk.copyTo(bytes);
                            if (writer) {
                                if (!bytes.length) throw new Error('Empty Opus packet');
                                encoding--;
                                queue.push({bytes, due, encodedAt:now});
                                peak = Math.max(peak, queue.length + Number(writing));
                                if (writing) prune();
                                else pump();
                                progress();
                            } else if (packetLimit) {
                                self.postMessage({bytes, encodedAt:performance.timeOrigin + now, outstanding:++outstanding,
                                    dropped, depth, packetDrops}, [bytes.buffer]);
                                encoding--;
                                dropped = depth = packetDrops = 0;
                            } else self.postMessage(bytes, [bytes.buffer]);
                        } catch (error) {
                            fail(error);
                        }
                    },
                });
                encoder.configure(config);
                self.postMessage('ready');
                return;
            }
            if (data.link) {
                link = data.link;
                packetLimit = data.packetLimit;
                capture = data.capture;
                isolation = data.isolation;
                if (isolation && capture) stages = new Float64Array(7 * 3);
                if (data.session) {
                    // One request at a time, either directly to the session
                    // Worker or via BrowserSender on the main thread.
                    const target = data.transport || self;
                    if (data.transport) {
                        target.onmessage = self.onmessage;
                        target.onmessageerror = fail;
                    }
                    deadlineMs = data.deadlineMs;
                    writer = {write(bytes, due, encodedAt) {
                        return new Promise((resolve, reject) => {
                            const dispatched = stages && performance.now();
                            if (stages) stage(3, dispatched - encodedAt);
                            settle = reply => {
                                if (reply.error) return reject(reply.error);
                                if (stages) {
                                    stage(4, Math.max(0, reply.checkedAt - performance.timeOrigin - dispatched));
                                    if (reply.accepted) {
                                        stage(5, reply.completedAt - reply.checkedAt);
                                        stage(6, reply.completedAt - performance.timeOrigin - due + deadlineMs);
                                    }
                                }
                                observe(due, reply.checkedAt - performance.timeOrigin);
                                resolve(reply.accepted);
                            };
                            target.postMessage({write:true, bytes, due:performance.timeOrigin + due}, [bytes.buffer]);
                        });
                    }};
                } else if (data.stream) {
                    deadlineMs = data.deadlineMs;
                    try { writer = data.stream.getWriter(); }
                    catch (error) { fail(error, true); return; }
                    writer.closed.catch(error => fail(error, true));
                }
                link.onmessageerror = fail;
                link.onmessage = self.onmessage;
                return;
            }
            if (data.pressureAck) { warning = false; return; }
            if (data.reply) {
                settle(data);
                settle = null;
                return;
            }
            if (data.ack) {
                if (writer) {
                    reporting = false;
                    if (sent || expired || packetDrops || peak || dropped) progress();
                } else if (!packetLimit) link.postMessage(1);
                else {
                    outstanding--;
                    // Flush trailing loss even if no more PCM arrives. One report
                    // per saturation episode, only after main has made progress.
                    if (packetDrops) self.postMessage(counters());
                }
                return;
            }
            if (data.loss) {
                dropped += data.loss;
                link.postMessage('reported');
                progress();
                return;
            }
            // Only send extra telemetry for outstanding worklet credits or loss.
            if (packetLimit) {
                encoding++;
                dropped += data.dropped;
                depth = Math.max(depth, data.depth);
                if (capture) {
                    const now = performance.now();
                    // Convert once per block so later wall-clock adjustments
                    // cannot change an in-flight deadline.
                    const elapsed = Date.now() - data.capturedAt;
                    if (!Number.isFinite(elapsed) || elapsed < 0) throw Error('Invalid PCM capture clock');
                    const start = now - elapsed;
                    if (stages) {
                        stage(0, data.readyAt - data.capturedAt);
                        stage(1, data.capturedAt + elapsed - data.readyAt);
                    }
                    warn(Math.max(data.depth, encoding), elapsed);
                    if (start + deadlineMs <= now) {
                        encoding--;
                        expired++;
                        observe(start + deadlineMs, now);
                        link.postMessage(1);
                        progress();
                        return;
                    }
                    // Allow up to limit-1 codec inputs in addition to the
                    // worklet's limit in transit. Above that, only output
                    // returns credit (at most 2*limit-1 PCM blocks total).
                    if (encoding >= 2 * packetLimit) throw Error('PCM credit overflow');
                    captures.push(stages ? {start, received:now} : start);
                    depth = Math.max(depth, encoding);
                    if (encoding < packetLimit) link.postMessage(1);
                }
            } else if (data.dropped || data.depth > 1) self.postMessage({dropped:data.dropped, depth:data.depth});
            const {samples, timestamp} = data;
            const {sampleRate, numberOfChannels} = config;
            const audio = new AudioData({
                format: 'f32-planar', data: samples, timestamp, sampleRate,
                numberOfChannels, numberOfFrames: samples.length / numberOfChannels,
            });
            try {
                encoder.encode(audio);
            } finally {
                audio.close();
            }
        } catch (error) {
            fail(error);
        }
    };
}

export async function startMicWorker(config, packet, report, limit, source, processor, channel, delivery, send, transport, timing, pressure) {
    const isolation = globalThis.ozmaAudioIsolation === true;
    const session = !!transport || ((isolation || globalThis.ozmaDirectMic === true) && typeof send === 'function');
    const provide = session ? null : globalThis.ozmaMicWritable;
    const deadlines = globalThis.ozmaAudioDeadlines === true;
    const capture = session && (isolation || globalThis.ozmaCaptureDeadline === true);
    if (!session && !deadlines && globalThis.ozmaIsolatedMic !== true && typeof provide !== 'function') return null;
    const deadlineMs = 100;
    const blob = new Blob([`(${encodeMic})();`], {type: 'text/javascript'});
    const url = URL.createObjectURL(blob);
    let worker;
    try {
        worker = new Worker(url, {name: 'ozma-mic-opus'});
    } finally {
        URL.revokeObjectURL(url);
    }

    return new Promise(resolve => {
        let pending = 0;
        let timer, node, direct = false, transferred = false;
        function stop() {
            if (!worker) return;
            transport?.stop();
            clearTimeout(timer);
            if (node) {
                node.onprocessorerror = null;
                node.port.onmessage = null;
                if (direct) source.disconnect();
                node.disconnect();
                node.port.close();
                node = null;
            }
            worker.onmessage = worker.onerror = worker.onmessageerror = null;
            const closing = worker;
            worker = null;
            if (!transferred) return closing.terminate();
            // Give abort a chance to cross the stream bridge. Never keep a
            // stuck Worker alive indefinitely or call dropped Wasm closures.
            const timeout = setTimeout(() => closing.terminate(), 500);
            closing.onmessage = ({data}) => {
                if (data === 'stopped') {
                    clearTimeout(timeout);
                    closing.terminate();
                }
            };
            closing.postMessage({stop:true});
        }
        function fail(error, lost = 0) {
            if (!worker) return;
            stop();
            if (direct) {source.connect(processor);processor.connect(source.context.destination);}
            console.warn('Mic Worker failed; using main thread', error);
            report(0, pending, 0, 0, -1, false, true, pending + lost);
            resolve(null);
        }
        function watchdog() {
            clearTimeout(timer);
            const due = performance.now() + 2000;
            timer = setTimeout(() => {
                // A delayed main-thread timer can beat queued packet handlers.
                if ((deadlines || transferred || session) && direct && performance.now() > due + deadlineMs) {
                    timer = setTimeout(() => fail('No encoder progress'), 250);
                } else fail('No encoder progress');
            }, 2000);
        }
        // A 20 ms input earns its credit back only when its Opus packet
        // reaches the main thread. This also bounds both message queues.
        function submit(samples, timestamp) {
            if (!worker) return -1;
            if (direct) return 0; // Ignore any stale ScriptProcessor callback.
            if (pending >= limit) return 0;
            try {
                worker.postMessage({samples, timestamp}, [samples.buffer]);
            } catch (error) {
                fail(error);
                return -1;
            }
            if (++pending === 1) watchdog();
            return pending;
        }
        worker.onerror = worker.onmessageerror = fail;
        worker.onmessage = async ({data}) => {
            // Pressure must never renew the progress watchdog. Each source
            // has one independent notification credit, even during page stalls.
            if (data.pressure) {
                pressure?.(false, data.depth, data.age);
                worker?.postMessage({pressureAck:true});
                return;
            }
            // Loss reports can continue indefinitely behind a stuck codec
            // or write. Only actual progress should renew the watchdog.
            const stalled = capture && data.delivery && !data.sent &&
                (data.writing || (data.encoding && !data.peak && !data.expired));
            if (!stalled) clearTimeout(timer);
            if (data === 'ready') {
                const context = source.context;
                if (context.audioWorklet && context.sampleRate === 48000) {
                    const url = URL.createObjectURL(new Blob([`(${collectMic})();`], {type:'text/javascript'}));
                    try {
                        await context.audioWorklet.addModule(url);
                        if (!worker) return;
                        node = new AudioWorkletNode(context,'ozma-pcm',{channelCount:2,channelCountMode:'explicit'});
                        node.onprocessorerror = fail;
                        const stream = typeof provide === 'function' ? provide(channel) : null;
                        if (stream != null && (!(stream instanceof WritableStream) || stream.locked))
                            throw new TypeError('Expected an unlocked mic WritableStream');
                        const {port1,port2} = new MessageChannel();
                        if (transport) {
                            const port = transport.take();
                            worker.postMessage({link:port1,packetLimit:limit,session,deadlineMs,capture,isolation,transport:port},[port1,port]);
                        } else if (session) {
                            worker.postMessage({link:port1,packetLimit:limit,session,deadlineMs,capture,isolation},[port1]);
                        } else if (stream != null) {
                            try {
                                worker.postMessage({link:port1,packetLimit:limit,stream,deadlineMs},[port1,stream]);
                                transferred = true;
                            } catch (error) {
                                port1.close();
                                port2.close();
                                if (!stream.locked) stream.abort().catch(() => {});
                                throw error;
                            }
                        } else worker.postMessage({link:port1,packetLimit:deadlines ? limit : 0},[port1]);
                        if (isolation && capture) node.port.onmessage = ({data}) => {
                            if (!node || !data.pressure) return;
                            pressure?.(true, data.depth, data.age);
                            node?.port.postMessage({pressureAck:true});
                        };
                        node.port.postMessage({link:port2,limit,capture,isolation:isolation && capture},[port2]);
                        direct = true;
                        processor.disconnect();
                        source.disconnect();
                        source.connect(node);
                        node.connect(context.destination);
                        watchdog();
                    } catch (error) { fail(error); return; }
                    finally { URL.revokeObjectURL(url); }
                }
                resolve({submit, stop, direct});
            } else if (session && data.write) {
                // Check again after main-thread stalls. Never call Wasm after
                // stop or retain a second packet while the send is pending.
                watchdog();
                try {
                    const checkedAt = performance.timeOrigin + performance.now();
                    const remaining = data.due - checkedAt;
                    const accepted = remaining > 0;
                    // Expiry itself is counted once in the Worker delivery report.
                    if (!capture) report(0, 0, 0, 0, Math.max(0, deadlineMs - remaining), false, false, 0);
                    if (accepted) await send(data.bytes);
                    const completedAt = isolation && accepted ? performance.timeOrigin + performance.now() : undefined;
                    worker?.postMessage({reply:true, accepted, checkedAt, completedAt});
                } catch (error) {
                    worker?.postMessage({reply:true, error:String(error) || 'Mic send failed'});
                }
            } else if ((transferred || session) && (data.delivery || data.error)) {
                report(data.dropped, data.depth, data.packetDrops, data.peak, -1, false, false, 0);
                if (data.samplesCount || data.stages) timing?.(data.samplesCount, data.total, data.max, data.stages);
                delivery(data.sent, data.size, data.expired, data.peak, !!data.writeError, data.lost || 0);
                if (data.error) return fail(data.error, data.encoding);
                worker.postMessage({ack:true});
                if (!stalled) watchdog();
            } else if (data.error) {
                report(data.dropped, data.depth, data.packetDrops, 0, -1, false, false, 0);
                fail(data.error, data.encoding);
            } else if (direct && deadlines) {
                const age = data.bytes ? Math.max(0, performance.timeOrigin + performance.now() - data.encodedAt) : -1;
                const late = age > deadlineMs;
                report(data.dropped, data.depth, data.packetDrops, data.outstanding || 0, age, late, false, 0);
                try {
                    if (data.bytes && !late) packet(data.bytes, true);
                    if (data.bytes && worker) worker.postMessage({ack:true});
                } catch (error) { fail(error); return; }
                if (worker) watchdog();
            } else if (direct && data instanceof Uint8Array) {
                packet(data,true);
                if (worker) { worker.postMessage({ack:true}); watchdog(); }
            } else if (direct && data?.depth) {
                report(data.dropped, data.depth, 0, 0, -1, false, false, 0);
                watchdog();
            } else if (data instanceof Uint8Array && pending > 0) {
                if (--pending) watchdog();
                packet(data,false);
            } else {
                fail(data);
            }
        };
        watchdog();
        try {
            worker.postMessage(config);
        } catch (error) {
            fail(error);
        }
    });
}
