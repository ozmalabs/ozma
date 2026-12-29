# Direct Ozma browser sessions

## Local bidirectional verification

From the workspace root on Linux with Xvfb, npm, Python aiohttp and Playwright Firefox installed, build the archive as described in the package README, then run:

```sh
cargo build --offline --locked -p ozma-node --example ov_browser --features webtransport
xvfb-run -a -s '-screen 0 640x480x24' sh -c 'OV_TEST_XVFB=$DISPLAY exec python3 -B ozma-video/endpoint/test_browser.py "${CARGO_TARGET_DIR:-target}/debug/examples/ov_browser"'
```

The harness installs the tarball, starts a loopback HTTP/3 listener and passes a disposable offer to Firefox through a private pipe. Run the example only through the harness: its stdout includes credentials. The test uses Firefox's synthetic camera and a disposable X11 display. It checks browser presentation, node-side camera decoding, local close and administrative termination in separate sessions. Both paths must stop capture, clear the browser canvas and discard the node's cached camera frame. Disconnect alone does not revoke a resumable grant; the harness explicitly terminates both grants.

The fixture also grants microphone uplink and checks Firefox's synthetic microphone through Opus decoding. Desktop audio stays off. Set `OV_BROWSER_SECONDS=30` for two 30-second measurement windows (default 3, range 1–40). `display`, `camera`, `encoded`, `sent`, `camera_bytes` and `microphone` are window deltas. The node's decoded counts are session totals, sampled separately. `first_output_lag_ms` samples browser counters at 5 ms intervals; it excludes the connection and remote decode. `ready_ms` includes connection and capture until three outputs per stream. Shutdown includes test harness overhead.

Browser stats distinguish submitted `cameraFrames`, WebCodecs output `cameraEncoded` and completed fragment writes `cameraSent`. A completed write does not acknowledge receipt. The camera sender buffers at most two pending units plus the active write, with 2 MiB per unit. It flushes on startup and when an earlier input remains buffered. Test codec latency and bitrate on each target browser.

## Integration

`continuousCapture(client,{scope,workload,currentScope,canReduce,resources,bytes,intervalMs})` observes an active HD camera and microphone. Supply fresh resource readings and explicit reduction permission. Two consecutive pressure intervals can call `reduce_camera_load()` once without restarting the track. Invalidate the opaque scope and invoke the returned stop function before replacing the track, changing workload or withdrawing authority. `OV_CONTINUOUS=1` exercises the policy with a simulated 410 kbit/s link and 160 kbit/s audio reservation.

`captureLedger()` from the session entry point stores up to 16 in-memory capture measurements. Call `observe({scope,workload,start,end,elapsedMs,bytes})` with two `client.stats()` snapshots from the same running track, monotonic elapsed milliseconds and a host memory estimate. Use stable opaque objects for scope and workload. `choose({scope,workload,resources,canReduce})` consumes a fresh `{observedMs,linkBps,audioBps,freeBytes}` budget and returns `hd`, `compact` or null. Entries expire after 60 seconds and resource observations after five. Failed intervals replace prior successes. This optional policy does not require a calibration round trip or delay initial capture. `OV_LIVE_ADMISSION=1` exercises admission during an intentional same-session capture restart; the first capture must already have an authorized profile.

`captureAdmission({scope,workload,profiles,canReduce,linkBps,audioBps,freeBytes})` synchronously selects `hd`, `compact` or null using existing host observations. Each profile supplies matching scope and workload, width, height, compatibility (`compatible:true`), `observedMs`, `expiresMs`, required `bps` and `bytes`, `samples`, `micDrops` and `maxAgeMs`. This experimental policy requires at least 50 samples, zero microphone losses and peak age below 80 ms. Compact requires explicit reduction permission. Null means the available profiles do not qualify; this opt-in policy does not initiate probing or alter default startup.

Audio isolation exposes cumulative `Samples`, `MeanMs`, `TotalMs` and `MaxMs` for `micCapture`, `micPcmQueue`, `micEncode`, `micPacketQueue`, `micTransportAdmission`, `micTransportWrite` and `micCaptureToComplete`. Expiry changes downstream sample counts; individual maxima may concern different packets. Completion ends at local write resolution. `audioPressure()` returns a per-session estimator: call it with `(client.stats(), performance.now())` every 50 ms. The studio opts in with `OV_PREDICT_PRESSURE=1`. Its short-term stage-cost projection affects optional video cadence only and never extends the audio deadline.

`globalThis.ozmaAudioIsolation = true` opts into capture deadlines, Worker transport and audio priority ahead of queued camera fragments. Watch `micWorkletPressure`, `micWorkerPressure` and `micPressureMaxMs`. Submitted writes cannot be preempted. With `globalThis.ozmaAdaptiveCadence = true`, host `ozmaMediaPressure` (0–2), queue depth and Worker delays can lower submission cadence to 15 or 10 fps. Only enable this when the application allows reduced cadence. Inspect `ozmaCameraCadenceDeferrals` separately from dropped frames. The studio harness uses `OV_AUDIO_ISOLATION=1 OV_ADAPTIVE_CADENCE=1`; `OV_SEPARATE_BROWSER=1` moves capture into a second Firefox instance on the same host.

Set `globalThis.ozmaWorkerCamera = true` before capture to transfer up to two outstanding VideoFrames for dedicated Worker AVC encoding. Capture, authorization, Annex B checks and packetization stay on the main thread. `ozmaWorkerCameraActive` becomes true on first encoded output. `globalThis.ozmaCaptureDeadline = true` enables a 100 ms deadline from the first Worklet sample to write admission on the direct Opus path. `micLatencySamples`, `micLatencyMeanMs` and `micLatencyMaxMs` include expired packets. Hardware capture, network delivery and playback are outside that interval. Browser test flags are `OV_WORKER_CAMERA=1 OV_CAPTURE_DEADLINE=1 OV_WORKER_TRANSPORT=1 OV_AUDIO_PRIORITY=1 OV_ISOLATED_MIC=1`.

`globalThis.ozmaWorkerTransport = true` before connecting moves the certificate-pinned WebTransport session and writers into a dedicated Worker. The Rust driver retains Hello/HelloAck and channel assignment. The direct Opus path uses a revocable private port. Camera batches are fragmented on the main thread. Separate receive credits cap 16 control chunks and 256 datagrams in transit to the page. Connection failure does not retry a possibly consumed admission URL. Check `workerTransportActive`, `workerTransportErrors`, `workerTransportMicPackets` and `workerTransportCameraFragments`. Use `OV_WORKER_TRANSPORT=1 OV_ISOLATED_MIC=1 OV_AUDIO_DEADLINES=1 OV_AUDIO_PRIORITY=1 OV_SMALL_CAMERA=1` in `test_browser.py` for compact capture. This remains experimental.

`globalThis.ozmaDirectMic = true` before capture enables the experimental Worker bridge to the existing negotiated microphone channel. `OV_DIRECT_MIC=1` asserts it was active in the browser test. The shared WebTransport datagram writer stays locked by the main-thread session; a bounded bridge delegates one write at a time. Main-thread stalls can still expire queued packets. Revocation stops pending writes; transmitted packets cannot be recalled. Keep this mode opt-in.

An optional host hook `globalThis.ozmaMicWritable = channelId => stream` can supply a fresh transferable `WritableStream` for the negotiated microphone channel. The dedicated encoder Worker writes raw Opus packets. The host must enforce current grants, framing, network limits and shutdown, and supply a sink that can make progress without main-thread callbacks for independent delivery. Returning `null` leaves the regular sender available. `micDirectPackets` counts stream acceptance. Eight slots and a 100 ms queue deadline bound new work; a write already submitted cannot be recalled. The Chromium test `ozma-web/tests/direct_mic.py` uses an in-memory sink and synthetic audio. It does not measure network delivery.

`globalThis.ozmaAudioDeadlines = true` opts into separate PCM and packet credits on the isolated AudioWorklet path. Run the fixture with `OV_AUDIO_DEADLINES=1 OV_AUDIO_PRIORITY=1 OV_ISOLATED_MIC=1`. Packets older than 100 ms from encode completion to receipt on the browser's main thread are discarded and counted. This threshold excludes capture, network and playback. Inspect `micPcmDrops`, `micPacketDrops`, `micDeadlineDrops`, `micSendDrops`, `micLatencySamples`, `micLatencyMeanMs` and `micLatencyMaxMs`. Fallback modes cannot promise the same timing policy.

`globalThis.ozmaAudioPriority = true` before capture opts into camera deferral under microphone pressure. The fixture flag is `OV_AUDIO_PRIORITY=1`. Stats include `cameraAudioDeferrals`, `cameraQueueHighWater`, `micEncodeHighWater` and `micSendHighWater`. Deferral does not preempt a submitted camera frame or guarantee uninterrupted audio.

Optional camera downshift: import `adaptCamera` from the session entry and call `const stop = adaptCamera(client,{canReduce:()=>policy.allowsCompact,bandwidthBps:()=>budget})` after capture starts. Stop monitoring on teardown. Two stressed intervals or a measured rate above twice the budget trigger one 640×360 encoder restart on the existing track with an independent picture. The monitor also checks microphone drops, encoder backlog and camera drops. This does not enforce a hard bitrate or automatically increase resolution. `OV_ADAPT_CAMERA=1` exercises this path with an artificial budget. Use only when reducing resolution is allowed.

For an explicitly selected smaller camera profile, call `await client.start_compact_capture(true)` from a user gesture. This caps the new camera at 640×360 and requests microphone capture. Pass `false` for camera only. Stop the previous camera before switching. A device that cannot satisfy the cap may reject the request. Normal `start_capture` keeps its existing ideal resolution. Set `OV_SMALL_CAMERA=1` in the test harness to exercise the compact API. This option does not guarantee audio continuity or change the node's downstream resolution.

Set `globalThis.ozmaIsolatedMic = true` before `start_capture` to try the optional 48 kHz AudioWorklet → dedicated Opus Worker path. The Worker needs WebCodecs and the page must permit blob Workers and worklet modules. A missing worklet can use the Worker with main-thread capture. Worker failure falls back to main-thread encoding. The transport stays on the main thread. Check `stats().micWorkerPackets` and `micWorkletPackets` to verify actual use; setting the flag alone is insufficient. The opt-in path limits outstanding 20 ms blocks to eight and reports drops separately from send failures. Use `OV_ISOLATED_MIC=1` in the native fixture. Retain the generated `session/snippets/` directory in deployments.

For an explicitly enabled backend (`SessionBackend::with_video_reports`), call `client.report_video_resources(JSON.stringify(report))` after initial playback. The optional OVR1 envelope uses the existing reliable telemetry channel with up to 1024 bytes of JSON. Unavailable capacity may discard a report. An observation is a performance hint, never an authorization grant. The example uses a fixed 2 Mbps reservation, a shared Unix millisecond clock and a maximum TTL of 30 seconds. Its single-session ledger rejects replayed reports. Normal playback does not depend on reports or reservations.

The backend may return OVO1 operations up to 4096 bytes each before expiry through a two-message queue. New reports supersede the previous response path. The session client emits `onStatus({type:'video_operation', detail})` with base64 bytes. Decode with `Uint8Array.from(atob(detail), c=>c.charCodeAt(0))` and pass to a receiver scoped to this session. The fixture samples 12 distinct decoded camera sequences at 32×24 luma resolution, maps each sample to opaque grayscale RGBA8, and selects an exact seed, bounding rectangle or sparse residual. A midpoint seed resets the dependency. Browser and node compare SHA-256 over all 12 reconstructed images. This experimental return stream uses the established session and is independent of display AVC prediction.

Import `session.js` to receive a node's display and publish camera/microphone
media over the same authenticated WebTransport session. This entry point uses
`ozma-web`'s own media and control protocols. It runs independently of any
WebRTC connection on the page. It accepts an Ozma session offer, not SDP or
an `RTCDataChannel`.

Serve `session.js` alongside the generated `session/ozma_web.js`, its WASM
file (`application/wasm`) and any generated snippets. Use a secure browser
context with WebTransport, WebCodecs and permission to use the requested
devices. Playback audio is best effort.

Your application supplies two values from a trusted node API:

- `offer`: the `offer` field from `POST /api/v1/sessions` or
  `POST /api/v1/sessions/:id/start`, as an object or JSON string. It must
  include the session token and a QUIC descriptor with an HTTPS endpoint.
  Keep this offer private; don't log it or embed it in a public bundle.
- `certificateDerBase64`: `certificate_der_base64` from
  `GET /api/v1/webtransport` on that node. The client pins the certificate
  for the handshake and checks the offer fingerprint when supplied.

## Receive and publish

This example assumes a `<canvas>` and buttons with IDs `publish`, `stop`,
`refresh` and `leave`. Call `join` with the two API response bodies. Handle
connection failures by catching the rejected `join` promise.

```js
import { connectOzmaSession } from './session.js';

export async function join(session, transport) {
  const controls = new AbortController();
  const client = await connectOzmaSession({
    canvas: document.querySelector('canvas'),
    offer: session.offer,
    certificateDerBase64: transport.certificate_der_base64,
    onStatus({ type, detail }) {
      console.log(type, detail);
      if (type === 'closed') controls.abort();
    },
  });
  console.log(client.status()); // connected is emitted before connect resolves

  if (client.status() === 'closed') return;
  const options = { signal: controls.signal };
  const click = (id, fn) => document.getElementById(id).addEventListener('click', fn, options);
  let starting;
  click('publish', async () => {
    if (starting) return;
    try {
      client.resume_audio();
      starting = client.start_capture(true, true); // camera, microphone
      await starting;
    } catch (error) {
      // One track can succeed even when the other fails.
      console.warn(error, client.capture_state());
    } finally {
      starting = undefined;
    }
  });
  click('stop', async () => {
    await starting?.catch(() => {}); // publish reports any error
    client.stop_capture(); // keep receiving
  });
  click('refresh', () => client.request_keyframe());
  window.addEventListener('blur', () => client.release_all(), options);
  click('leave', async () => {
    controls.abort();
    await starting?.catch(() => {});
    client.close();
  });
}
```

Receiving starts automatically. For listen-only playback, call `resume_audio()`
from a click without starting capture. For camera only, use
`await client.start_capture(true, false)`. Serialize capture changes and wait
for pending permission prompts to finish before teardown. `request_keyframe()`
asks the node to refresh the display; the client automatically handles incoming
camera keyframe requests.

`connectOzmaSession` returns the generated `OzmaClient`. Its single listener
receives `{type, detail}` strings for subsequent notifications, including
`session`, `event`, `error`, `keyframe_request`, `bye`, `closing` and `closed`.
`set_listener(fn)` replaces `onStatus`. Use `last_error()` for the latest
failure and `stats()` for counters such as `videoFrames` and `cameraFrames`.
On remote `closed`, detach UI handlers as on local leave. `release_all()`
releases held input. `close()` schedules capture shutdown, input release,
Bye and transport close. Call `free()` only once all pending calls have
settled and no handlers will use the client again; it only frees the JS/WASM
handle and cannot substitute for `close()`.

For direct bindings, `await initOzmaSession()` before using the named exports
`OzmaClient.connect(canvas, offerJson, certificateDerBase64)` or
`jsCodeToHid(event.code)`. The helper initializes automatically. To override
the WASM location, call `await initOzmaSession({ module_or_path: wasmUrl })`
before the first connection. Concurrent calls share the first initialization.
