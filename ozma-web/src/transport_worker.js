// SPDX-License-Identifier: AGPL-3.0-only
// Only this isolate opens the connection. Never replay an admission URL on
// failure: it may already have consumed the session's single-use credential.
function runTransport() {
    let session, reliable, writer, mic, closed = false, generation = 0;
    let isolation, pendingMic;
    // Separate credits keep a stalled page from building unbounded Worker
    // messages or exhausting the reliable control lane with video traffic.
    const lanes=[{credits:16},{credits:256}];
    let micWritten = 0, reporting = false;
    function reportMic() {
        if (reporting || !micWritten) return;
        reporting = true;
        self.postMessage({micWritten});
        micWritten = 0;
    }
    function revoke(camera = true) {
        mic?.close();
        mic = null;
        pendingMic = null;
        if (camera) generation++;
    }
    function finish(error, info) {
        if (closed) return;
        closed = true;
        revoke();
        try { session?.close(info); } catch {}
        self.postMessage({end:true, error:error ? 'WebTransport operation failed' : null});
    }
    async function read(stream, datagram) {
        const reader = stream.getReader();
        const lane=lanes[Number(datagram)];
        while (!closed) {
            if (!lane.credits) await new Promise(resolve=>lane.resume=resolve);
            if (closed) return;
            const {done, value} = await reader.read();
            if (done) return finish();
            lane.credits--;
            self.postMessage({chunk:value, datagram}, [value.buffer]);
        }
    }
    async function connect({url, pin, prioritize}) {
        isolation = prioritize;
        session = new WebTransport(url, {
            serverCertificateHashes:[{algorithm:'sha-256', value:pin}],
            requireUnreliable:true, allowPooling:false,
        });
        session.closed.then(() => finish(), finish);
        await session.ready;
        const limit = session.datagrams.maxDatagramSize;
        if (!(limit > 1)) throw Error('No datagrams');
        writer = session.datagrams.writable.getWriter();
        const stream = await session.createBidirectionalStream();
        reliable = stream.writable.getWriter();
        self.postMessage({limit});
        read(stream.readable, false).catch(finish);
        read(session.datagrams.readable, true).catch(finish);
    }
    // A private port carries raw Opus only. The encoder cannot select a
    // channel, change the negotiated limit or close the session writer.
    function attach({port, channel, max}) {
        revoke(false);
        mic = port;
        port.onmessage = async ({data:{bytes, due}}) => {
            if (port !== mic) return;
            // The Opus Worker permits one outstanding request. Reserve its
            // turn before waiting for the current datagram to complete.
            let release;
            if (isolation) pendingMic = new Promise(resolve => { release = resolve; });
            try {
                if (!(bytes instanceof Uint8Array) || !bytes.length || bytes.length > max)
                    throw Error('Invalid Opus packet');
                const packet = new Uint8Array(bytes.length + 1);
                packet[0] = channel;
                packet.set(bytes, 1);
                await writer.ready;
                if (port !== mic) return;
                const checkedAt = performance.timeOrigin + performance.now();
                const accepted = checkedAt < due;
                let completedAt;
                if (accepted) {
                    await writer.write(packet);
                    if (isolation) completedAt = performance.timeOrigin + performance.now();
                    micWritten++;
                    reportMic();
                }
                port.postMessage({reply:true, accepted, checkedAt, completedAt});
            } catch {
                port.postMessage({reply:true, error:'Microphone write failed'});
            } finally {
                if (release) {
                    if (mic === port) pendingMic = null;
                    release();
                }
            }
        };
    }
    async function write({id, packets, camera}) {
        const epoch = generation;
        let written = 0;
        try {
            for (const packet of packets) {
                // Immediately resolved writes can otherwise monopolize the
                // microtask queue and prevent delivery of the private port.
                if (camera && isolation && mic && written && written % 8 === 0) {
                    if (globalThis.scheduler?.yield) await scheduler.yield();
                    else await new Promise(resolve => setTimeout(resolve, 0));
                }
                await writer.ready;
                while (camera && pendingMic && mic && !closed && epoch === generation) {
                    await pendingMic;
                    await writer.ready;
                }
                if (closed || (camera && epoch !== generation)) break;
                await writer.write(packet);
                written++;
            }
        } catch { /* Reject this access unit; Rust requests a keyframe. */ }
        self.postMessage({id, camera, written, failed:written !== packets.length});
    }
    self.onmessage = ({data}) => {
        if (closed) return;
        if (data.credit !== undefined) {
            const lane=lanes[data.credit];
            lane.credits++;
            lane.resume?.();
            lane.resume=null;
        }
        else if (data.micAck) { reporting = false; reportMic(); }
        else if (data.url) connect(data).catch(finish);
        else if (data.port) attach(data);
        else if (data.revoke) revoke(data.revoke === 'all');
        else if (data.packets) write(data).catch(finish);
        else if (data.frame) reliable.write(data.frame).catch(finish);
        else if (data.close) {
            revoke();
            reliable.close().then(() => finish(null, data.close), finish);
        }
    };
}

export function workerRequested() {
    return globalThis.ozmaWorkerTransport === true || globalThis.ozmaAudioIsolation === true;
}

export function openTransport(url, pin) {
    return new Promise((resolve, reject) => {
        const blob = new Blob([`(${runTransport})();`], {type:'text/javascript'});
        const src = URL.createObjectURL(blob);
        let worker;
        try { worker = new Worker(src, {name:'ozma-transport'}); }
        finally { URL.revokeObjectURL(src); }
        let ended = false, waiting, timer, serial = 0, lease;
        const incoming = [], pending = new Map();
        const stats = {workerTransportActive:false, workerTransportMicPackets:0,
            workerTransportCameraFragments:0, workerTransportErrors:0};
        function stop(error) {
            if (ended) return;
            ended = true;
            stats.workerTransportActive = false;
            if (error) stats.workerTransportErrors++;
            lease = null;
            incoming.length=0;
            waiting?.(null);
            for (const request of pending.values()) request.reject(Error('Transport closed'));
            pending.clear();
            reject(Error('Worker WebTransport connection failed'));
        }
        function dispose(error) {
            clearTimeout(timer);
            stop(error);
            worker.terminate();
        }
        const bridge = {
            get closed() { return ended; },
            get failed() { return stats.workerTransportErrors > 0; },
            snapshot(target) { Object.assign(target, stats); },
            receive() {
                if (incoming.length) {
                    const data=incoming.shift();
                    worker.postMessage({credit:Number(data.datagram)});
                    return Promise.resolve(data);
                }
                if (ended) return Promise.resolve(null);
                return new Promise(resolve => { waiting = resolve; });
            },
            reliable(frame) { worker.postMessage({frame}, [frame.buffer]); },
            send(packets, camera) {
                if (ended) return Promise.reject(Error('Transport closed'));
                return new Promise((resolve, reject) => {
                    const id = ++serial;
                    worker.postMessage({id, packets, camera}, packets.map(p => p.buffer));
                    pending.set(id, {resolve, reject});
                });
            },
            microphone(channel, max) {
                if (ended || lease) return null;
                // Reserve before awaiting AudioWorklet setup so stop invalidates
                // even a capture whose permission/startup is still pending.
                const token = lease = {
                    take() {
                        if (lease !== token || ended) throw Error('Capture revoked');
                        const {port1, port2} = new MessageChannel();
                        worker.postMessage({port:port1, channel, max}, [port1]);
                        return port2;
                    },
                    stop() { if (lease === token) bridge.revoke('mic'); },
                };
                return token;
            },
            revoke(scope = 'all') {
                lease = null;
                if (!ended) worker.postMessage({revoke:scope});
            },
            close(closeCode, reason) {
                if (ended) return;
                stop(false);
                timer = setTimeout(() => dispose(false), 500);
                worker.postMessage({close:{closeCode, reason}});
            },
        };
        worker.onerror = worker.onmessageerror = () => dispose(true);
        worker.onmessage = ({data}) => {
            if (data.end) return dispose(data.error);
            if (ended) return;
            if (data.limit) {
                bridge.limit = data.limit;
                stats.workerTransportActive = true;
                resolve(bridge);
            } else if (data.micWritten) {
                stats.workerTransportMicPackets += data.micWritten;
                worker.postMessage({micAck:true});
            }
            else if (data.id) {
                if (data.camera) stats.workerTransportCameraFragments += data.written;
                const request = pending.get(data.id);
                pending.delete(data.id);
                if (data.failed) request.reject(Error('Datagram write failed'));
                else request.resolve();
            } else if (waiting) {
                worker.postMessage({credit:Number(data.datagram)});
                waiting(data);
                waiting = null;
            } else incoming.push(data);
        };
        worker.postMessage({url, pin, prioritize:globalThis.ozmaAudioIsolation === true});
    });
}
