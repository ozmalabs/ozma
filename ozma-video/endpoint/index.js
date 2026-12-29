// SPDX-License-Identifier: AGPL-3.0-only
import init, { Track } from './core/ozma_video_wasm.js';
export { Reconstruction, TemporalReceiver, ProgressiveReceiver } from './core/ozma_video_wasm.js';
export { decoderProfiles } from './profiles.js';
export { motionLink } from './motion_link.js';
export { regionalLink } from './regional.js';
export { catchupReceiver } from './catchup.js';
export { publicationCatalogue } from './publication.js';
export { incrementalCatalogue } from './incremental.js';
export { startPicture, deliverStartup } from './startup.js';
export { createMotionProcessor } from './motion_gpu.js';
export { motionWireReceiver } from './motion_wire.js';
export { observeResources, mediaWindow, audioPressure } from './resources.js';
export { selectPlacement } from './placement.js';
export { compositor } from './composition.js';
export { nestedCompositor } from './nested.js';
export { colourCompositor } from './colour.js';
export { regionalRecording } from './recording.js';
export { durableRecording } from './durable.js';
export { residentCompositor } from './resident.js';
export { executionGraph, planBatch, batchDispatcher, representationJob, representationStream } from './graph.js';
export { encodeOperation, operationReceiver } from './operations.js';
export { createProcessor, createResidentProcessor } from './gpu.js';
export { pacedChannel } from './pacing.js';
export { tiledReceiver } from './tiles.js';
export { referenceStore } from './references.js';
export { hybridReceiver, codecStartup } from './hybrid.js';

let loading;
export function initialize(options) {
  return loading ??= init(options).catch(error => { loading = undefined; throw error; });
}

// A dedicated, already authorized binary channel, one message per fragment.
// The caller owns WebSocket / RTCDataChannel setup and the control path.
export function channel(link, highWater = 2 * 1024 * 1024) {
  if (!Number.isSafeInteger(highWater) || highWater < 1115) throw new RangeError('highWater');
  link.binaryType = 'arraybuffer';
  return {
    send(packets) {
      const size = packets.reduce((sum, p) => sum + p.length, 0);
      if (![1, 'open'].includes(link.readyState) || link.bufferedAmount + size > highWater) return false;
      for (const packet of packets) link.send(packet);
      return true;
    },
    listen(receive, close) {
      const message = e => receive(new Uint8Array(e.data));
      link.addEventListener('message', message);
      link.addEventListener('close', close);
      link.addEventListener('error', close);
      return () => {
        link.removeEventListener('message', message);
        link.removeEventListener('close', close);
        link.removeEventListener('error', close);
      };
    }
  };
}

export async function endpoint({ transport, track = 0, codec = 'vp8', canvas, onFrame,
  onEncoded, onRefresh, onError = console.error, canSend = () => true, canReceive = () => true }) {
  await initialize();
  if (!Number.isInteger(track) || track < 0 || track > 255) throw new RangeError('track');
  const ctx = canvas?.getContext('2d');
  const core = new Track(track);
  let closed = false, encoder, decoder, detach, stopSource, key = true, requested = false;
  let lastStamp = -1, generation = 0;
  let submitted = 0, encoded = 0, flushing = false, drainTimer;
  const counters = { sent: 0, received: 0, rendered: 0, dropped: 0, refreshes: 0 };
  const samples = { encodeMs: [], decodeMs: [], processMs: [] };
  const inputs = new Map(), chunks = new Map();
  function mark(map, timestamp) {
    if (map.size >= 64) map.delete(map.keys().next().value);
    map.set(timestamp, performance.now());
  }
  function record(series, start) {
    if (start === undefined) return;
    if (series.length >= 120) series.shift();
    const end = performance.now();
    series.push({ end, duration: end - start });
  }
  function clear() { if (ctx) ctx.clearRect(0, 0, canvas.width, canvas.height); }
  function close() {
    if (closed) return;
    closed = true;
    clearTimeout(drainTimer);
    generation++;
    detach?.(); stopSource?.();
    if (encoder && encoder.state !== 'closed') encoder.close();
    if (decoder && decoder.state !== 'closed') decoder.close();
    core.free(); clear();
  }
  function permit(check) {
    if (closed) return false;
    try { if (check() === true) return true; } catch (error) { close(); throw error; }
    close(); return false;
  }
  function recover() {
    if (closed) return;
    core.invalidate();
    if (!requested) { requested = true; counters.refreshes++; onRefresh?.(); }
  }
  function publishEncoded(data, independent) {
    if (!permit(canSend)) return false;
    if (!(data instanceof Uint8Array) || !data.length || data.length > 4505600) throw new RangeError('access unit');
    if (key && !independent) { counters.dropped++; return false; }
    const packets = core.packetize(Boolean(independent), data);
    key = true;
    if (transport.send(packets) !== true) { counters.dropped++; return false; }
    key = false; counters.sent++; return true;
  }
  function drainAvc() {
    if (closed || flushing || submitted === encoded) return;
    clearTimeout(drainTimer);
    flushing = true;
    const through = submitted;
    encoder.flush().catch(error => { if (!closed) onError(error); }).finally(() => {
      flushing = false;
      if (!closed && submitted > through && submitted > encoded) drainAvc();
    });
  }
  function publish(frame, config = {}) {
    if (!permit(canSend)) return false;
    if (!encoder) {
      encoder = new VideoEncoder({
        output(chunk) {
          if (closed) return;
          encoded++;
          record(samples.encodeMs, inputs.get(chunk.timestamp));
          inputs.delete(chunk.timestamp);
          const data = new Uint8Array(chunk.byteLength);
          chunk.copyTo(data);
          try { publishEncoded(data, chunk.type === 'key'); } catch (e) { close(); onError(e); }
        },
        error(e) { close(); onError(e); }
      });
      try {
        encoder.configure({ codec, width: frame.displayWidth, height: frame.displayHeight,
          bitrate: config.bitrate ?? 2_000_000, framerate: config.framerate ?? 30,
          latencyMode: 'realtime', ...(codec.startsWith('avc1') ? { avc: {format: 'annexb'} } : {}) });
      } catch (error) { close(); throw error; }
    }
    if (encoder.encodeQueueSize >= 3) { counters.dropped++; return false; }
    mark(inputs, frame.timestamp);
    encoder.encode(frame, { keyFrame: key || config.keyFrame === true });
    submitted++;
    if (codec.startsWith('avc1')) {
      if (submitted === 1 || submitted - encoded > 1) drainAvc();
      else drainTimer = setTimeout(drainAvc, 33);
    }
    return true;
  }
  function receive(packet) {
    if (!permit(canReceive)) return;
    let picture;
    try {
      if (!(packet instanceof Uint8Array) || packet.length > 1115) throw new RangeError('fragment');
      picture = core.receive(packet);
    } catch (error) { recover(); onError(error); return; }
    if (!picture) { if (core.missing) recover(); return; }
    const independent = picture.key, sequence = picture.sequence, data = picture.take();
    requested = false; counters.received++;
    if (ctx || onFrame) {
      try {
        if (!decoder) {
          const active = ++generation;
          decoder = new VideoDecoder({
            output(frame) {
              try {
                if (active !== generation || !permit(canReceive)) return;
                record(samples.decodeMs, chunks.get(frame.timestamp));
                chunks.delete(frame.timestamp);
                const start = performance.now();
                if (ctx) ctx.drawImage(frame, 0, 0, canvas.width, canvas.height);
                counters.rendered++; onFrame?.(frame);
                record(samples.processMs, start);
              } finally { frame.close(); }
            },
            error(e) { if (active === generation && !closed) { decoder = undefined; recover(); onError(e); } }
          });
          decoder.configure({ codec, optimizeForLatency: true });
        }
        if (decoder.decodeQueueSize >= 4) {
          counters.dropped++; generation++; decoder.close(); decoder = undefined; recover(); return;
        }
        lastStamp = Math.max(lastStamp + 1, Math.floor(performance.now() * 1000));
        mark(chunks, lastStamp);
        decoder.decode(new EncodedVideoChunk({ type: independent ? 'key' : 'delta', timestamp: lastStamp, data }));
      } catch (error) { close(); onError(error); return; }
    }
    onEncoded?.({ data, key: independent, sequence, codec });
  }
  function publishVideo(video, config) {
    if (closed || stopSource) throw new Error('closed or already publishing a source');
    let handle;
    const stop = () => { if (stopSource === stop) { video.cancelVideoFrameCallback(handle); stopSource = undefined; } };
    const next = time => {
      if (closed || stopSource !== stop) return;
      try {
        const frame = new VideoFrame(video, {timestamp: Math.floor(time * 1000)});
        try { publish(frame, config); } finally { frame.close(); }
        if (!closed) handle = video.requestVideoFrameCallback(next);
      } catch (e) { close(); onError(e); }
    };
    handle = video.requestVideoFrameCallback(next); stopSource = stop; return stop;
  }
  try { detach = transport.listen(receive, close); } catch (e) { close(); throw e; }
  return { publish, publishVideo, publishEncoded, receive, close, revoke: close,
    takeSamples(maxAgeMs = 5000) {
      if (!Number.isFinite(maxAgeMs) || maxAgeMs < 0) throw new RangeError('sample age');
      const cutoff = performance.now() - maxAgeMs;
      return Object.fromEntries(Object.entries(samples).map(([k, values]) =>
        [k, values.splice(0).filter(v => v.end >= cutoff).map(v => v.duration)]));
    },
    requestKeyframe() { key = true; }, invalidate: recover,
    stats: () => ({ ...counters, submitted, encoded, closed }) };
}
