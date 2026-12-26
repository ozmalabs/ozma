// Local AV1 IVF playback. The caller owns the audio clock and chooses the codec string.
async function bytes(file, offset, size) {
    if (offset + size > file.size) throw new RangeError('Truncated IVF');
    const buffer = await file.slice(offset, offset + size).arrayBuffer();
    if (buffer.byteLength !== size) throw new RangeError('Short IVF read');
    return new DataView(buffer);
}

export async function openIvf(file) {
    const header = await bytes(file, 0, 32);
    if (header.getUint32(0) !== 0x444b4946 || header.getUint16(4, true) !== 0 ||
        header.getUint16(6, true) !== 32 || header.getUint32(8) !== 0x41563031) {
        throw new RangeError('Expected AV01 IVF version 0');
    }
    const width = header.getUint16(12, true), height = header.getUint16(14, true);
    const rate = header.getUint32(16, true), scale = header.getUint32(20, true);
    if (!width || !height || width % 2 || height % 2 || width * height > 8388608 ||
        !rate || !scale || file.size === 32) throw new RangeError('Invalid IVF geometry or timebase');
    async function* packets() {
        let offset = 32, start, last = -1;
        while (offset < file.size) {
            const h = await bytes(file, offset, 12);
            const size = h.getUint32(0, true), pts = h.getBigUint64(4, true);
            if (!size || size > 32 * 1024 * 1024) throw new RangeError('Invalid IVF packet size');
            start ??= pts;
            const timestamp = Number(((pts - start) * BigInt(scale) * 1000000n + BigInt(rate) / 2n) / BigInt(rate));
            if (!Number.isSafeInteger(timestamp) || timestamp <= last) throw new RangeError('Invalid IVF timestamp');
            const data = await bytes(file, offset + 12, size);
            yield {type: offset === 32 ? 'key' : 'delta', timestamp, data};
            last = timestamp;
            offset += 12 + size;
        }
    }
    return {width, height, packets};
}

export function mediaClock(now = () => performance.now()) {
    let base = 0, anchor = null;
    const time = () => base + (anchor === null ? 0 : Math.round((now() - anchor) * 1000));
    return {
        time, paused: () => anchor === null,
        play() { anchor ??= now(); },
        pause() { base = time(); anchor = null; },
    };
}

// Sample the existing audio playhead every tick, including stalls and rate changes.
export function audioClock(audio) {
    return {time: () => Math.round(audio.currentTime * 1e6), paused: () => audio.paused || audio.seeking,
            ended: () => audio.ended};
}

/** Advance through frames in presentation order. Owns all enqueued VideoFrames. */
export function presentationQueue(clock) {
    const frames = [];
    let dropped = 0, last = -1, maxLateUs = 0;
    return {
        push(frame) {
            if (!Number.isSafeInteger(frame.timestamp) || frame.timestamp <= last || frames.length >= 16) {
                frame.close();
                throw new RangeError('Unexpected decoded frame order or queue overflow');
            }
            last = frame.timestamp;
            frames.push(frame);
        },
        take() {
            if (clock.paused()) return null;
            const t = clock.time();
            if (!Number.isSafeInteger(t) || t < 0) throw new RangeError('Invalid media clock');
            if (!frames.length || frames[0].timestamp > t) return null;
            while (frames.length > 1 && frames[1].timestamp <= t) {
                frames.shift().close();
                dropped++;
            }
            const due = frames.shift();
            maxLateUs = Math.max(maxLateUs, t - due.timestamp);
            return due;
        },
        clear() { for (const frame of frames.splice(0)) frame.close(); },
        stats: () => ({queued: frames.length, dropped, maxLateUs}),
    };
}

/** Start paused with mediaClock(), or follow an externally controlled audioClock(). */
export function playIvf(source, pipeline, {codec, clock = mediaClock(), present = () => {},
                                          animation = globalThis, hardwareAcceleration = 'no-preference'}) {
    const queue = presentationQueue(clock);
    const packets = source.packets();
    let stopped = false, reading = false, drained = false, tick = null, submitted = 0, presented = 0;
    let held = null;
    let resolve, reject;
    const done = new Promise((ok, fail) => { resolve = ok; reject = fail; });
    const stats = () => ({...queue.stats(), ...pipeline.stats(), submitted, presented});
    const decoder = new VideoDecoder({
        output(frame) {
            if (stopped) return frame.close();
            try { queue.push(frame); } catch (error) { finish(error); }
        },
        error: finish,
    });
    function finish(error) {
        if (stopped) return;
        stopped = true;
        if (tick !== null) animation.cancelAnimationFrame(tick);
        if (decoder.state !== 'closed') decoder.close();
        queue.clear();
        held?.close();
        held = null;
        packets.return();
        pipeline.dispose();
        if (error) reject(error);
        else resolve(stats());
    }
    async function pump() {
        if (reading || drained) return;
        reading = true;
        try {
            while (!stopped && queue.stats().queued + decoder.decodeQueueSize < 6 &&
                   submitted - presented - queue.stats().dropped < 12) {
                const packet = await packets.next();
                if (stopped) return;
                if (packet.done) {
                    await decoder.flush();
                    drained = true;
                    return;
                }
                decoder.decode(new EncodedVideoChunk(packet.value));
                submitted++;
            }
        } catch (error) { finish(error); }
        finally { reading = false; }
    }
    async function draw() {
        tick = null;
        if (stopped) return;
        let frame;
        try {
            if (clock.ended?.()) return finish();
            frame = held ?? queue.take();
            const uploaded = !!held;
            held = null;
            if (frame) {
                if (!uploaded) await pipeline.updateVideo(frame);
                if (stopped) return;
                if (clock.paused() || clock.time() < frame.timestamp) {
                    held = frame;
                    frame = null;
                    tick = animation.requestAnimationFrame(draw);
                    return;
                }
                present(pipeline.render(), frame.timestamp);
                presented++;
            }
            if (drained && !queue.stats().queued) return finish();
            if (!reading && !drained && !queue.stats().queued && !decoder.decodeQueueSize &&
                submitted - presented - queue.stats().dropped >= 12) {
                throw new Error('Decoder exceeded IVF presentation buffer');
            }
            pump();
            if (!stopped) tick = animation.requestAnimationFrame(draw);
        } catch (error) { finish(error); }
        finally { frame?.close(); }
    }
    try {
        decoder.configure({codec, hardwareAcceleration, optimizeForLatency:true});
        pump();
        tick = animation.requestAnimationFrame(draw);
    } catch (error) { finish(error); }
    return {clock, stats, done, stop: () => finish()};
}
