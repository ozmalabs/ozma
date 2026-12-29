// SPDX-License-Identifier: AGPL-3.0-only

// Self-contained Blob worker. Only configuration and individual VideoFrames
// cross this boundary; the device, session and datagram writer stay in Rust.
function encodeCamera() {
    let encoder, failed = false;
    function fail(error) {
        if (failed) return;
        failed = true;
        self.postMessage({error: String(error)});
    }
    self.onmessageerror = fail;
    // Serialize flush barriers with submissions, including compact restarts.
    // The sender retains each credit until the corresponding barrier arrives.
    let tail = Promise.resolve();
    self.onmessage = ({data}) => {
        tail = tail.then(async () => {
            if (failed) return data.frame?.close();
            if (data.config) {
                if (!encoder) encoder = new VideoEncoder({
                    error: fail,
                    output(chunk) {
                        // EncodedVideoChunk is serializable. Rust performs its
                        // usual size and Annex B checks before copying bytes.
                        try { self.postMessage({chunk}); } catch (e) { fail(e); }
                    },
                });
                encoder.configure(data.config);
                await encoder.flush();
                self.postMessage({ready: true});
                return;
            }
            try {
                encoder.encode(data.frame, {keyFrame: data.key});
            } finally {
                data.frame.close();
            }
            await encoder.flush();
            self.postMessage({done: true});
        }).catch(fail);
    };
}

// One controller per capture. The host owns pressure; only the cumulative
// number of intentionally skipped, otherwise eligible ticks is shared.
export function cameraCadence() {
    let level = 0, quiet = 0, elapsed = 3;
    return {
        defer(backlog, blocked, key) {
            if (globalThis.ozmaAdaptiveCadence !== true) {
                level = quiet = 0;
                elapsed = 3;
                return false;
            }
            const host = globalThis.ozmaMediaPressure;
            const pressure = Math.max(blocked ? 2 : backlog,
                host === 1 || host === 2 ? host : 0);
            // Back off immediately; require a second of lower pressure per
            // recovery step. At 30 Hz the three rates are 30, 15 and 10 fps.
            if (pressure >= level) {
                level = pressure;
                quiet = 0;
            } else if (++quiet >= 30) {
                level--;
                quiet = 0;
            }
            elapsed = Math.min(3, elapsed + 1);
            if (blocked) return false;
            if (key || elapsed > level) {
                elapsed = 0;
                return false;
            }
            globalThis.ozmaCameraCadenceDeferrals = (globalThis.ozmaCameraCadenceDeferrals ?? 0) + 1;
            return true;
        },
    };
}

let active = 0;
export async function startCameraWorker(config, init) {
    if (globalThis.ozmaWorkerCamera !== true) return null;
    const url = URL.createObjectURL(new Blob([`(${encodeCamera})();`], {type: 'text/javascript'}));
    let worker;
    try {
        worker = new Worker(url, {name: 'ozma-camera'});
    } finally {
        URL.revokeObjectURL(url);
    }
    let stopped = false, started = false, activated = false, barrier, timer;
    // Flush acknowledgements are FIFO and bounded by the two worker credits.
    const submitted = [];
    let slowest = 0;
    function stop(reason = new Error('Camera stopped')) {
        if (stopped) return;
        stopped = true;
        clearTimeout(timer);
        worker.onmessage = worker.onerror = worker.onmessageerror = null;
        worker.terminate();
        barrier?.reject(reason);
        barrier = null;
        if (activated) globalThis.ozmaWorkerCameraActive = --active > 0;
    }
    function fail(reason) {
        if (stopped) return;
        stop(reason);
        if (started) init.error(reason);
    }
    worker.onerror = worker.onmessageerror = e => fail(new Error(e.message || 'Camera worker failed'));
    worker.onmessage = ({data}) => {
        if (stopped) return;
        if (data.error) return fail(new Error(data.error));
        if (data.ready) {
            clearTimeout(timer);
            barrier.resolve();
            barrier = null;
        } else if (data.done) {
            const start = submitted.shift();
            if (start != null) slowest = Math.max(slowest, performance.now() - start);
        } else if (data.chunk) {
            if (!activated) {
                activated = true;
                active++;
                globalThis.ozmaWorkerCameraActive = true;
            }
            init.output(data.chunk);
        }
    };
    function reconfigure(config) {
        return new Promise((resolve, reject) => {
            if (stopped || barrier) throw new Error('Camera worker unavailable');
            barrier = {resolve, reject};
            timer = setTimeout(() => fail(new Error('Camera worker configuration timed out')), 5000);
            try { worker.postMessage({config}); } catch (e) { fail(e); }
        });
    }
    await reconfigure(config);
    started = true;
    const full = () => stopped || !!barrier || submitted.length >= 2;
    return {
        stop, full, reconfigure,
        delayLevel() {
            const age = submitted[0] == null ? 0 : performance.now() - submitted[0];
            const delay = Math.max(age, slowest);
            slowest = 0;
            return delay >= 66 ? 2 : delay >= 33 ? 1 : 0;
        },
        submit(frame, key) {
            if (full()) throw new Error('Camera worker unavailable');
            try {
                worker.postMessage({frame, key}, [frame]);
                submitted.push(globalThis.ozmaAdaptiveCadence === true ? performance.now() : null);
            } catch (e) {
                stop(e);
                throw e;
            }
        },
    };
}
