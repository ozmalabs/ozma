# @ozmalabs/ozmavideo · experimental browser endpoint

## Browser graph API

`incrementalCatalogue({dispatcher,profiles,canView,present,epoch,width,height})` applies small ordered route changes for one viewer. Call `apply({revision:1,upsert:[route]})` then `apply({revision:2,withdraw:[route.id]})` as local session state changes. Each route carries an opaque reference generation. `deliver({sequence,digest,limits,frames})` verifies the staged packed RGBA8 output before commit. A different generation requires `base:null`. Preserve already verified decoder profiles; no capability probe or network negotiation occurs here. A rejected delta requires the host to stop dispatch until its trusted state is current. See `incremental.test.mjs` for examples.

After `build.sh`, `python3 -B verify_package.py` checks the local archive against package metadata, installs it offline with lifecycle scripts disabled, exercises the public exports and WASM reconstruction, and prints file hashes. This preflight does not publish anything.

`publicationCatalogue({bindings,maxBytes,maxEntries})` holds the latest verified RGBA8 snapshot for each local publication, scope, epoch, observation and representation. `offer` copies and hashes a trusted source tick; `select` is synchronous and returns an owned copy. Exact requests require the target digest. An approximate binding requires a host-verified `maxError` in byte values and an approximate request with explicit `tolerance`. The catalogue does not derive error bounds or authorize remote producers. Use `withdraw` on grant changes. The full pixel SHA-256 differs from the ordered regional digest exposed by `regionalLink` as `frame.digest`.

`catchupReceiver({...regionalOptions,canReplay,canView})` accepts a contiguous clocked prefix starting at position one via `append(buffer)`. `await drain()` verifies and presents buffered history before switching the same decoder to live consumption. Subsequent `append` and `drain` calls require live authority; the original subscription owns feedback. Supply `onFrame(frame,isLive)`. A gap, malformed record or exhausted budget ends the receiver. This is a bounded handoff for one operation history; switching encoders still requires independent reference evidence.

On a reopened durable recording, `exportSpan({from,to,canExport,write})` reads an inclusive range beginning at an independent anchor. Supply a separate synchronous export permission and an asynchronous `write(sequence,buffer)` destination that validates records and enforces its own retention and delivery grants. Withdrawal stops further reads. Already exported copies have a separate lifetime. The studio test enables a bounded SQLite export and a loopback relay with `OV_REBROADCAST=1 OV_DURABLE=1 OV_RECORD_MIRROR=1 OV_STUDIO_FULL=1`. `OV_CDN_PLAYBACK=1` adds computation and reuse of three encoded variants of an independent synthetic recording while the studio streams.

`representationStream({dispatcher,profiles,canView,present})` binds an independent stream to the dispatcher. Call `deliver({epoch,sequence,offers,limits})` with locally authenticated offers. Supply a stable opaque `reference` object for a codec prediction generation. Change it on decoder reset; start the new generation with `base:null`. The stream may retry a ready raw anchor after failed preparation within the original deadline. `present` is synchronous and must return true to advance history. Call `close()` on withdrawal.

`await durableRecording({...options,id,expiresAt})` stores clocked operations in IndexedDB. Use a session-scoped identifier and absolute expiry in milliseconds. Register `record` before decoding; `await flush()` then `await close()` before opening with `reopen:true` for read-only replay. The session owner must `await withdraw()` on revocation. Expiry cleanup runs while open and on subsequent database opens. Storage is local to the origin; avoid shared or untrusted origins. `OV_DURABLE=1 OV_RECORD_MIRROR=1` exercises close, reopen, replay, seek and withdrawal in the studio fixture.

`batchDispatcher({capacity,reserved,clock})` holds resources across asynchronous preparation and releases them after all selected jobs settle. Submit `representationJob({stream,epoch,sequence,limits,offers,profiles,commit})` objects with `dispatcher.submit(jobs)`. Use a stable local identity object per independently granted stream, BigInt positions, and a fresh identity on regrant. Set `limits.maxError` and `limits.exact`. Each ready offer supplies a placement route, `kind`, `maxError`, `base` (null for independent content), synchronous `lease()` and asynchronous `prepare(once)`. A codec requires matching decoder evidence. Validate prepared pixels before returning true from synchronous `commit`; a failed commit must leave the previous reference intact. Scope work objects and callbacks locally. `once(op)` runs a reserved shared operation's `execute()` once per batch under its own `lease()`; keep the result immutable. Supply bounded, cancellable preparation since reservations last until settlement. Admission is joint and commits are independent. `revoke(stream)` invalidates pending commits. `close()` fences all streams.

`regionalRecording` takes the regional decoder configuration plus `scope`, `canView(scope)`, `maxFrames` and `maxBytes`. Register `record` as the first message listener on an ordered clocked link. `await replay({from,to,onFrame})` decodes from the nearest retained independent anchor and suppresses preroll. Tile-only playback must begin at an anchor. Capture and playback are separate phases in this in-memory fixture. The host owns recording permission independently of live viewing; call `withdraw()` on idle revocation. `OV_RECORD_MIRROR=1` enables synthetic mirror recording with independent anchors every 300 positions, including an extra full seed cost at each boundary.

`await residentCompositor({canvas,sources,layout})` keeps source layers in WebGPU textures. Replace `layout` with `nodes,root` for recursive groups. Shared groups retain premultiplied linear Rec.709 values in rgba16float textures. Pass authorized RGBA8 updates with `push(id,sequence,updates,revision)` and call `revoke(id)` on withdrawal. Supports linear and sRGB inputs and clipped sRGB output. The optional `OV_RESIDENT=1` Chromium studio test uses SwiftShader. Presentation counts measure submissions. Physical scanout and hardware acceleration are unverified.

`planBatch({jobs,capacity,reserved,nowMs})` plans one scheduling interval. Use nonnegative integer `computeUs`, `bytes` (resident memory), `bps`, `encodes` and `decodes` costs for each work object and capacity. Reserve audio and existing workload first. Jobs supply `id`, placement `limits`, optional `optional:true` for probes and `routes`. Each route is a placement candidate with `compatible:true`, `authorized:true` and a `work` array. Intern identical work objects only inside a compatible authority, codec, observation and reference scope. Always use distinct objects for independent links. Placement byte and bandwidth limits here apply to incremental cost. Search considers mandatory jobs first, up to 512 states, 128 jobs, 32 routes per job and 32 work objects per route. A null result means no plan was found within budget. Recheck authority, leases and resource reservations at dispatch. See `batch.test.mjs` for competing routes.

`colourCompositor({sources,nodes,root,output,canvas})` accepts explicit source `profile` values, e.g. `{primaries:'rec2020',transfer:'pq'}`. Supply straight floating-point RGBA with `push(id, sequence, samples)`. Intermediate values are premultiplied linear XYZ D65 in absolute units. Choose an output profile, `peakNits` and `toneMap` (`clip` or `shoulder`). `read()` returns floating-point RGBA; canvas output is limited to sRGB. This reference implementation is separate from the damage-based canvas path.

### Ready startup representations

`await deliverStartup({frame,raw,representations,canView,onFrame,onPreview,Reconstruction,ProgressiveReceiver,profiles,store,...limits})` derives offers from authenticated local packet sets. Each representation supplies `records` (an OVC1/OVZ1 pair or OZP1 header and four passes) and `cost` (`observedMs`, `expiresMs`, `scratchBytes`, `decodeMs`, optional `previewMs` or `passMs`). The host binds the immutable records to `frame` including epoch, sequence and lowercase SHA-256 digest. Selection uses the limits below, retries other ready representations on failure, and checks the exact output before calling `onFrame`. Decode timing is estimated; the final deadline check can suppress late output but cannot preempt a running decoder. Local records are already available, so byte costs model transport. No network fetch is initiated.

`startPicture({frame,canView,store,profiles,offers,linkBps,deadlineMs,maxBytes,memoryBytes,tolerance})` makes a synchronous decision for one authenticated picture. Supply a `referenceStore` destination with its expected digest, current authority and a trusted list of already available representations for that same picture. A retained hit consumes the destination sequence. Otherwise each offer specifies `kind` (`raw`, `codec`, `progressive`), `ready`, `exact`, `bytes`, `decodeMs`, `scratchBytes`, and for compressed options `observedMs` and `expiresMs` in Unix milliseconds. Codec options require `profile` evidence from `decoderProfiles`. Optional `preview` contains `bytes`, `decodeMs` and `error`. The selector minimizes time to permitted output while requiring the complete exact representation to fit. It never initiates a probe. The host still dispatches the offer and verifies the resulting pixels. Null means no admitted representation.

### Live selective repair and composition

On clocked links, `updatesOnly:true` supplies detached tile snapshots in `frame.updates` and omits `frame.pixels`. Retain a destination surface, apply each update at its x/y coordinates, and clear missing regions on partial delivery. The first picture seeds the entire surface. `tileBytes` and `fullCopyBytes` count callback pixel buffers, excluding decoder and canvas traffic. Studio reports include Linux host PSI and sampled process-tree counters; RSS can count shared pages more than once.

`nestedCompositor({canvas,sources,nodes,root})` accepts independently authorized source descriptors and composition nodes `{id,width,height,layout:[{id,x,y}]}` in back-to-front order. Each push supplies a complete source and optional damage rectangles: `push(id,sequence,surface,revision,dirty)`. It propagates changes through reachable parents once per transaction. Use `revoke(id)` on withdrawal and `close()` on teardown. Limits: 64 vertices, 128 edges, eight levels, 128 expanded paths, 16 Mi aggregate pixels and 32 rectangles per push. Integer magnification only. The browser canvas fixture uses ordinary RGBA8 surfaces.

Full studio uses a shared 60 Hz source clock. Count bit 30 adds a big-endian u64 observation tick after the 48-byte header and selects SHA-256 of the ordered concatenation of the decoded tile SHA-256 digests. The receiver hashes changed and repaired tiles only. `frame.tick` identifies the source observation; `frame.sequence` remains contiguous per link. `skippedTicks` counts intervening observations. Four-picture feedback for this mode appends one byte from `pressure()` (0 normal, 1 reduced, 2 high). Slow links can skip source observations independently. `OV_MEDIA_NODE` adds an authenticated Firefox capture session on another page using the disposable Xvfb wrapper. Set `OV_STUDIO_REPORT` to a new result file. The studio WebSocket and WebTransport fixture remain separate connections.

Run `python3 -B ozma-video/endpoint/test_studio.py target/release/examples/ov_sfu` with the rebuilt package. Optional `OZMA_CHROMIUM` selects Chromium instead of Firefox. The loopback server uses separate signed desktop and camera sessions, synthetic RGBA sources, and four-picture windows. `OV_STUDIO_FULL=1 OV_STUDIO_FRAMES=600` adds a second authorized desktop receiver and uses 1920×1080 with 135 tiles. The server shares up to eight immutable desktop inputs and their digests within this fixture. Each link keeps its own encoder history. `regionalLink` accepts one dedicated ordered socket, the tiled receiver configuration, `onFrame`, `onRegions`, `onClose` and `onError`. Reports start with an eight-byte sequence. Up to 32 regions retain the four-byte mask. Larger sources use ordered groups (one byte group index plus a nonzero four-byte mask), up to 4096 regions. Integers are big endian. The top bit of the update count indicates input reuse. Record digests detect accidental payload damage; the host must authenticate the source, manifest and channel. The example clears missing regions before compositing unaffected updates. Unknown framing errors terminate the link. Clear the display and call `close()` on local revocation.

For direct WebGPU canvas output call `await wireReceiver.present(canvas)` after a verified seed or update. The canvas dimensions must match exactly. `seed` and `apply` accept `{copy:false}` as the final argument when the caller needs no returned pixels. Sparse changes read back destination rows into a verified CPU shadow before a full checksum. Dense updates use full readback. This assumes unchanged GPU pixels still match the verified predecessor. Close the receiver on revocation even while idle.

### Direct worker transport and progressive startup

For adaptive feedback set `adaptive:true` in `motionLink` and `adaptive=true` on the example WebSocket URL. The configured window is an upper bound. The server starts at one and embeds a countdown in the envelope. An optional `windowLimit()` callback returns an integer cap (0 closes the receiver). `mediaWindow({freeBytes,packetBytes,linkBps,audioBps,deadlineMs,processMs,micPending,micAgeMs,observedMs,expiresMs})` estimates this cap from remaining resources and recent audio pressure. Reserve resident buffers separately. This is host-provided telemetry. Run `OV_ADAPT_WINDOW=1 OV_WINDOW=8 OV_FEEDBACK_MS=25 OV_CORRUPT=1 OV_WORKER_FRAMES=240` with `test_worker.py` for the synthetic pressure case. `OV_ANCHOR=4` inserts independent pictures every fourth sequence, at additional bandwidth cost.

For GPU execution prepare `wireReceiver=await motionWireReceiver({width,height,epoch,revision,canView})` before opening the test connection and pass it to `motionLink`, which owns its lifetime. This path retains a verified CPU reference for recovery. The fixture selects it when `OZMA_CHROMIUM` names a Chromium executable. Keep the immediate WASM path available while probing GPU support.

After `initialize()`, attach `motionLink({link,TemporalReceiver,ProgressiveReceiver,width,height,epoch,revision,canView,onFrame,onClose,onError,windowSize})` to a fresh dedicated ordered WebSocket. Each `onFrame({sequence,pixels,seed})` receives a verified RGBA8 picture. Returning `false` discards dependent updates until an independent seed at the next window. Call `close()` and clear displayed pixels on revocation. The application owns authorization. The first picture needs no reference handshake. Use the same `windowSize` as the server's `window` query parameter (1–8, default 1). One cumulative report per window bounds speculative work; loss can suppress up to seven pictures. The client bounds pending media to one window and rejects configurations exceeding 68 MiB of queued message capacity.

By default only the final picture is released. Explicitly supply an integer `tolerance` and `onPreview({pixels,maxError})` only when the consumer permits approximate content. The native startup format carries four successive two-bit passes per channel, including alpha. Cumulative worst-case errors are 63, 15, 3, 0. The `OZP1` stream sends each pass as soon as it is encoded, switching to raw for any pass where run-length encoding cannot save bytes. Worst-case cost is raw plus 76 bytes before the envelope. The original fixed plan (raw plus 52 bytes) is still accepted. Preview bounds are on stored channel values, before any compositing. Host-provided transport integrity and publication binding are required.

Run `python3 -B ozma-video/endpoint/test_worker.py target/release/examples/ov_sfu` after rebuilding the package and server. The fixture uses two separate Firefox instances, signed disposable local grants, a scrolling 320×192 source, independent confirmations and selective revocation. Its cache assumes the deterministic test generator; live source keys must include exact input identity. Do not expose the test server or log its credential URLs.

Use `OV_WINDOW=8 OV_FEEDBACK_MS=25 OV_WORKER_FRAMES=240` with the fixture to delay feedback on the client. Compare `OV_WINDOW=1` on the same workload. The timer simulates feedback delay only. Measurement ends inside the last picture callback before the final acknowledgement.

`createMotionProcessor({width,height})` accepts `await processor.apply(prior, regions)`. Each region specifies `x,y,width,height,dx,dy` and optional packed byte deltas in `correction`. Reads use immutable prior pixels at `(x+dx,y+dy)`; later writes win on overlap. For resident chains call `await processor.seed(prior)`, then `const ref=await processor.update(regions)` and `await processor.readback(ref)` only when pixels are needed. Only the two newest references survive. Reseed after device loss. The API operates on decoded operations, independently of the CPU OVT1 wire parser. Check `processor.backend` and call `processor.close()`.

### Independent codec pictures and exact continuation

`codecStartup({Reconstruction,width,height,epoch,sequence,canView,onFrame,tolerance,onPreview})` accepts one trusted pair of independent OVC1 `.base` and OVZ1 `.refine` messages via successive `await receive(bytes)` calls. Only a positive explicit tolerance can release a verified preview. The refinement binds the decoded base and target digests and carries DEFLATE-compressed RGBA byte differences. Authenticate both records together with their grant and position. A false result requires an independent fallback. The persistent benchmark now exports both files; regenerate samples before `test_hybrid_browser.py`.

`decoderProfiles({Reconstruction,capacity:32,ttlMs:60000})` keeps bounded compatibility evidence for one decoder environment. Supply a trusted representative OVC1 sample to `probe({bytes,width,height})` in the background. `lookup({codec,profile,width,height,corrected,error})` returns synchronously and misses until verified. Invalidate on provider changes, call `close()` on teardown and continue verifying live digests. An incompatible or busy decoder must never delay a compatible first picture.

After `initialize()`, `new TemporalReceiver(width,height,epoch,revision)` provides native OVT1 reconstruction. Call `seed(1n,rgba)` with an independent confirmed reference and `apply(2n,packet)` for the next picture. Only acknowledge successful outputs. Authenticate messages and check current grants in the host; free the receiver on withdrawal or changes of epoch or revision. A rejected operation leaves the previous reference usable. The test `test_motion_browser.py` accepts a native `OV_MOTION_EXPORT` file and optional `OZMA_CHROMIUM` executable override.

`hybridReceiver({Reconstruction,width,height,canView,onFrame,onRefresh,maxError:0})` accepts OVO1 and OVC1 on one ordered stream. Await each `receive(Uint8Array)` before the next. An accepted independent codec picture becomes the reference for subsequent OVO1 edits. OVC1 is a 36-byte big-endian header (`>4sBBHQQHHII`), a 32-byte SHA-256 of the expected output, an independent AVC Annex B, HEVC Annex B or AV1 OBU picture, then an optional OVD1 correction. Codec IDs are 1, 2 and 3 respectively. Fields after codec: maximum error, conversion profile, epoch, sequence, width, height and the two payload sizes. Sender error assertions require trusted quality evidence. The digest checks agreement with the sender's output, not its distance to an unknown original.

Profile 0 uses provider RGBA conversion. Profile 1 requires even-sized I420 and deterministic limited-range integer conversion as in `hybrid.js`. Missing decoder support, unavailable planes or mismatched reference pixels require an independent refresh. Do not retry indefinitely with an incompatible profile. A custom `decode({codec,width,height,data,canonical})` may return a packed RGBA8 `Uint8Array`. See `interop/persistent` for real samples. The browser receiver accepts independent codec units only; ongoing codec prediction remains separate.

### Full-frame tiled delivery

For known transport omissions, opt into `onRegions({epoch,sequence,missing,updates})` on the synchronous receiver. Pass `lost:[tileId,...]` from the authenticated manifest; `count` includes missing records. Unaffected updates continue, and complete `onFrame` delivery waits for independent seeds covering all gaps. Callers must invalidate missing regions and request repair. Unknown damage still requests a full refresh. Exercise the scripted selective repair with `OV_TILE_REPAIR=1 OV_MIXED=1 OV_TILE_FRAMES=240`.

`await receiver.receiveMixed(manifest,records)` also accepts independent OVC1 tiles with zero declared error. A failed decoder or digest rejects the whole batch and requests refresh. The authenticated producer remains responsible for the error claim. The asynchronous path snapshots up to 72 MiB of input and decodes codec tiles serially. Use `receive` for synchronous operation-only batches. `OV_TILE_FRAMES=240` expands the local 1080p comparison to ten times its default duration.

For mixed OVT1 and OVO1 tile histories supply `TemporalReceiver` and the authorized `revision` BigInt to `tiledReceiver`. `OV_MIXED=1` enables the native mixed-region compiler in the 1080p test below. `OV_SCROLL=1` alone generates identical source content using the spatial-only baseline. Use separate output directories. Frame manifests are test-side metadata and excluded from record sizes.

Use `tiledReceiver({Reconstruction,width,height,tile,canView,onFrame,onRefresh})` after `initialize()`. Bind it to an authenticated publication. Pass `receive({epoch,sequence,refresh,count}, records)` one complete ordered frame at a time. Epoch and sequence are unsigned BigInts. Each record is a Uint8Array with a four-byte big-endian row-major tile index and an OVO1 operation. The authenticated manifest must supply the expected count independently; omit unchanged tiles. A refresh must seed all tiles. Missing or inconsistent dependencies block dependent output and coalesce refresh requests. A new epoch requires a complete refresh. `onFrame` receives owned packed RGBA8 pixels; the host owns display clearing on revocation. Close with `close()`.

The browser accepts up to 4096 tiles, 8192 per dimension in pixels and 64 MiB of output. Budget extra space for history, staged tiles, output copies, transport and WASM. The Rust scheduler charges four bytes per ID; account for length fields, manifests and network overhead separately. The test stream prefixes each record with its size as a big-endian u32.

`referenceStore({publications,maxBytes,maxEntries})` retains exact receiver snapshots. Each grant has `id,scope,epoch,revision,expiresAt,canProduce,canView`. `advertise({id,epoch,revision,sequence,width,height,pixels})` asynchronously hashes a private snapshot. When a digest is already known, `lookup(target)` then `resolve(target,advertisement)` can provide owned pixels across publications in the same authorized scope. Target metadata includes its own publication, sequence and `digest`. Send normally on a miss. Expire with `tick()`, revoke with `revoke(id)`, and close on teardown. Pending hashes have a separate byte allowance equal to the cache limit.

From the repository root after building the npm archive:

```sh
cargo build --release --locked --offline -p ozma-node --example ov_tiles
python3 -B ozma-video/endpoint/test_tiles.py target/release/examples/ov_tiles /tmp/opencode/new-tiles-run
python3 -B ozma-video/interop/archive/verify.py /tmp/opencode/new-tiles-run/tiles.bin
```

Use a fresh directory. The test uses three Firefox processes, synthetic 1080p pictures, one intentionally damaged stream, and role changes for one 128×128 tile. Loopback HTTP and test credentials are for this harness only. Timing excludes transport and hashing. The archive stores per-tile dependencies; keep frame manifests alongside it for full scene replay.

### Network operations and regional processing

`encodeOperation` and `operationReceiver` exchange one binary OVO1 message per operation. The 41-byte big-endian header carries a kind, publication epoch, base and output sequences, rectangle and payload length. Bind each receiver to one authorized publication and validate the sender separately. Keep snapshots and keys out of logs.

```js
import { initialize, Reconstruction, encodeOperation, operationReceiver, createProcessor } from '@ozmalabs/ozmavideo';
await initialize();
const receiver = operationReceiver({Reconstruction, width:320, height:180,
  canView:()=>session.mayView, onRefresh:()=>control.requestKeyframe(),
  onPicture:({epoch,sequence,pixels})=>present(epoch,sequence,pixels)});
const message = encodeOperation({kind:'seed',epoch:1n,next:1n,width:320,height:180,data:rgba});
// Send the message on an authorized ordered binary channel. On receipt:
receiver.receive(message);
// Optional exact replacement backend. Inspect processor.backend before reporting placement.
const processor = await createProcessor({width:320,height:180});
try {
  const next = await processor.replace(rgba,{x:0,y:0,width:1,height:1,data:Uint8Array.of(0,0,0,255)});
} finally { processor.close(); receiver.close(); }
```

A seed starts a new epoch. `replace` and `residual` require `base`, its immediate successor `next`, and an exact region. Resume after a switch by sending an independent checkpoint under a higher epoch. Old epochs cannot replace it. Release the receiver and clear any host-owned output on revocation. Limit transport message sizes before allocation. `createProcessor` may use WebGPU or CPU and returns a CPU-readable result. This path does not keep a full graph resident on the GPU.

### Local conference qualification

`createResidentProcessor({width,height})` keeps an RGBA8 frame between replacements. Await `seed(rgba)`, then each `replace({x,y,width,height,data})` sequentially. Only `read()` copies the resident frame back to the host. Call `close()` on teardown. Initial lack of WebGPU selects CPU; device loss after seeding requires a new processor and independent seed. This covers packed region writes, not GPU codec prediction or display.

`pacedChannel(channel(link), {bps,burstBytes})` enforces a byte budget per complete encoded picture. `setRate(0)` empties the budget and pauses acceptance. Resuming accrues credit at the new rate. Include fragment headers and size the burst for an independent frame. Refused pictures cause the endpoint to request an independent encode on the next submission. `OV_IMPAIR=1` temporarily pauses the blue publisher for three submissions in the second batch and verifies recovery at the remaining subscriber. This is sender-side admission control, not network traffic shaping.

Build `cargo build --locked --offline -p ozma-node --example ov_sfu --example ov_browser`. Set `OV_SFU` to the absolute path of the `ov_sfu` executable before running `test_browser.py`. `OV_BATCH=300` runs two batches of 300 frames per publisher with withdrawal between them. Without `OV_SFU`, the original Python relay is used. The separate operations channel uses per-participant ephemeral credentials. Both WebSocket servers are loopback fixtures with credentials in URLs; do not expose them or log URLs. The native relay uses a fixed room policy independent of the production controller. Use `OZMA_WEBGPU_TEST=1` and optionally `OZMA_CHROMIUM=/path/to/chrome` for browser GPU parity tests in the Node test suite.

The root module also exports `observeResources`, `selectPlacement`, `executionGraph`, `compositor` and the WASM `Reconstruction` class. Start an already compatible stream immediately. Sample and optimize later, outside the first-picture path.

```js
import { observeResources, executionGraph, initialize, Reconstruction, compositor } from '@ozmalabs/ozmavideo';
const report = await observeResources({codec:'vp8', width:160, height:96,
  samples: media.takeSamples(), ttlMs:5000});
const graph = executionGraph({limits:{latencyMs:40,bps:2e6,bytes:8e6,exact:true},
  routes:[{candidate:{id:'local',site:'browser',resources:report,operations:['decode','process'],
    networkMs:0,bps:0,bytes:160*96*4,exact:true},authorized:()=>session.mayView,
    dispatch:packet=>{media.receive(packet);return true;}}]});
// graph.submit(packet) returns the dispatched route ID, or null. Refresh with
// graph.observe('local', newerReport); graph.revoke('local') removes it.
await initialize();
const ref = new Reconstruction(2,1);
try {
  ref.seed(1n,new Uint8Array(8));
  ref.replace(1n,2n,1,0,1,1,Uint8Array.of(255,0,0,255));
  const rgba = ref.pixels();
} finally {ref.free();}
const gallery = compositor({canvas:outputCanvas,layout:[
  {id:'speaker',x:0,y:0,width:160,height:96,canView:()=>session.mayView}]});
// In onFrame(frame), push once with an increasing BigInt sequence:
// gallery.push('speaker', ++sequence, frame); gallery.revoke('speaker'); gallery.close();
```

`takeSamples(maxAgeMs=5000)` drains up to 120 recent timings per operation. Use distinct input timestamps. Encode/decode include browser queue time; processing measures synchronous drawing and the frame callback. Reports use p95 milliseconds and Unix millisecond validity. Missing observations are null. Keep them scoped to the measured codec, size and workload. Send via an existing authenticated control path. An available WebGPU adapter does not establish hardware codec support.

Routes bind synchronous host dispatchers returning `true` on acceptance, independent authorization checks and workload estimates. Eligible empty-operation routes forward first. Otherwise total estimated latency, bandwidth and bytes rank eligible routes. `exact` describes preservation of the agreed representation; lossy capture is not pixel-exact. The host must provision remote execution, verify grants and retain decoder dependencies when switching. Replan at independent pictures or other safe graph boundaries. `observe` accepts only newer observations, and `close` removes every route.

Use one reconstruction per publication epoch. `residual(base,next,x,y,w,h,packet)` applies packed RGBA8 OVD1 corrections. Both replacement and residual require the immediate successor. A newer seed recovers after loss. Bounds: 8192 per dimension and 64 MiB per reference; budget snapshot copies separately. Authenticate inputs externally. The canvas compositor uses browser 2D color handling, up to 32 slots and 16 megapixels combined snapshots. Call `tick()` on policy changes. For renewal use `renew(id,{revision,canView,expiresAt})` and supply that higher BigInt revision as the fourth `push` argument. `expiresAt` uses Unix milliseconds. Use a dedicated canvas.

Run `node --test ozma-video/endpoint/*.test.mjs` from the workspace, then the packaged browser test described in `session.md`. It also exercises three Firefox processes, selective forwarding, per-viewer revocation, placement and reconstruction. Remote roles use a loopback test harness with injected link estimates.

This package can publish and subscribe concurrently, render to canvas, or forward compressed access units. It has two entry points. `@ozmalabs/ozmavideo/session` uses the existing authenticated Ozma WebTransport session including camera, microphone, audio and controls; see [session.md](session.md). The root module is a smaller, video-only Rust/WASM framer with WebCodecs and replaceable transports. It runs without a WebRTC peer connection over a dedicated WebSocket, or on a dedicated RTCDataChannel alongside standard WebRTC tracks. The latter carries Ozma packets, not RTP. A generic WHIP/WHEP peer needs a gateway.

```js
import { channel, endpoint } from '@ozmalabs/ozmavideo';
// link is an open, authenticated WebSocket or RTCDataChannel. Use a fresh
// link per authorized publication epoch, one agreed track in each direction.
const media = await endpoint({
  transport: channel(link), track: 0, codec: 'vp8', canvas: remoteCanvas,
  canSend: () => session.mayPublish, canReceive: () => session.mayView,
  onRefresh: () => control.requestKeyframe(), onError: console.error
});
// A remote refresh request is delivered over your existing control channel.
control.onKeyframeRequest = () => media.requestKeyframe();
// Use a playing local <video> backed by your MediaStream, or submit individual
// application-owned VideoFrame objects with media.publish(frame).
const stopPublishing = media.publishVideo(localVideo, {bitrate: 1_500_000});
// On grant expiry, revoke and clear the remote canvas immediately.
session.onRevoke = () => media.revoke();
```

The embedding application owns authority, transport setup, control messages, expiry timers, microphone/camera permission and track lifetime. Never share a channel between grants. Use HTTPS and WSS in production. Call `close()` on teardown; it detaches handlers and closes codecs. Close the channel and stop source tracks separately. `canSend` and `canReceive` are synchronous local guards, defaulting to true on the assumption of an already authorized link. They do not authenticate remote peers. The host must stop delivery on revocation even when no more frames arrive. No greeting, codec discovery or per-picture ACK is required. Both peers must already agree on codec and dimensions. For AVC use a supported `avc1` codec string and Annex B. WebCodecs availability is browser-specific.

`onFrame(frame)` borrows a decoded frame until the callback returns. Clone to keep it. `publish(frame)` leaves ownership with its caller. For an authorized forwarding node omit canvas and onFrame and supply `onEncoded: ({data,key}) => downstream.publishEncoded(data,key)`; data is an owned Uint8Array. Propagate refresh requests upstream. Use one encoder or one encoded source per outgoing track. A `false` publish result indicates a dropped or rejected submission. Inspect `stats()` for queue drops. For unreliable transports call `invalidate()` on detected loss and supply an `onRefresh` handler. The core requires consecutive per-publication sequence numbers and an independent restart after gaps. The native session entry uses its own framing and admission rules.

The root transport implements `listen(receive,close) => detach` and synchronous `send(Uint8Array[]) => boolean`. Each array item is one Ozma video fragment (15-byte header, up to 1,100 payload bytes). Up to 4,096 fragments per picture, four incomplete pictures, 2 MiB default channel high-water mark. This profile carries no separate audio clock or PTS. WebCodecs timestamps are assigned on reception. A WebSocket may head-of-line block. Do not point the media-only channel adapter directly at a native session URL.

Build from the workspace root with the Rust wasm32-unknown-unknown target, wasm-bindgen CLI matching Cargo.lock, cached crates and npm: `bash ozma-video/endpoint/build.sh`. Install the local `dist/*.tgz` with npm. Preserve the generated modules' relative `.wasm` URLs and serve them as `application/wasm`. Use `initialize({module_or_path: ...})` for an explicit module URL before creating endpoints. The package is unpublished.
