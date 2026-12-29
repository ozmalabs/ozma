# OzmaVideo · runtime and qualification

## Bidirectional browser endpoint

Build `@ozmalabs/ozmavideo` with `bash ozma-video/endpoint/build.sh`. The [endpoint](endpoint/README.md) publishes application frames or a video source, subscribes, renders, and forwards encoded media. The separate [session entry](endpoint/session.md) packages the authenticated WebTransport client with camera and microphone publishing. Run `python3 -B ozma-video/endpoint/test_browser.py` with aiohttp, Playwright and Firefox to install and exercise the generated archive. Uses synthetic frames and loopback sockets only.

## Multi-process and recovery fixtures

- `OV_MOTION_EXPORT=/tmp/opencode/new-worker.bin cargo run --release --offline --locked -p ozma-node --example ov_worker` runs an independent pinned localhost QUIC worker. It holds the current decoded image and verified incoming delta. The scheduler charges a shared upload and each eligible response. The controller supplies fixture viewer IDs and trusted reference confirmations. The worker can forward a compatible operation or supply an independent seed, rechecking withdrawal at dispatch. The output file must be new. Run `python3 -B ozma-video/endpoint/test_motion_browser.py /tmp/opencode/new-worker.bin` to replay viewer one's stream through the installed WASM package. Figures include application messages in both directions, excluding QUIC overhead and certificate provisioning. The fixture models 100 Mbps links; measured worker ingest time estimates downstream decoding. See [comparative workloads](interop/workloads/README.md) for independent 1080p measurements.
- `cargo test --release --locked --offline -p ozma-video --lib benchmark_motion -- --ignored --nocapture` compares acknowledged-frame OVT1 prediction with tile updates. See [persistent codec measurements](interop/persistent/README.md) for the separate PyAV workload.

- The [tiled endpoint](endpoint/README.md) receives all-or-nothing batches from `tiles::TiledEncoder`, with a separate reference sequence per tile. `ov_tiles` emits synthetic full-resolution records. The Firefox test consumes [reopened archive](interop/archive/README.md) bytes, verifies whole-frame digests and exercises distributed tile placement and recovery.
- Run `python3 -B ozma-video/interop/hybrid/benchmark.py --bound 8 > /tmp/opencode/regions.json` and `cargo run --locked --offline -p ozma-node --example ov_hybrid < /tmp/opencode/regions.json` for [regional codec trials](interop/hybrid/README.md) and native deadline-aware selection. The fixture assumes compatible decoders and a known base. Timing includes process startup; the benchmark envelopes are not the OVO1 live protocol.

- `live::LiveEncoder` compares the exact sizes of an independent RGBA8 seed, a bounding replacement and a sparse OVD1 correction including framing. `schedule` returns `Ok(None)` without advancing state if the complete operation exceeds the caller's budget. After a failed write, force an independent seed. The sample browser session returns twelve 32×24 grayscale previews from distinct camera frames over the already negotiated telemetry channel and checks reconstruction digests. This is a small auxiliary stream, not a full-resolution colour transport.
- The `ov_sfu` example now provisions independent Ozma sessions per room path, verifies signed session-bound credentials on connection, and checks the active session at each fragment. Roles and room policy remain test-defined. `OV_IMPAIR=1` exercises a temporary sender budget cut; see `endpoint/README.md`.

- [Authenticated advertisements](../ozma-node/examples/ov_advertise/README.md) feed the reservation ledger from pinned QUIC senders. One configured grant owns a single all-or-nothing cohort. `reserved_edges` reports link charges after each accepted revision. Expiry is evaluated on updates and dispatch checks; advertised facts do not themselves authorize media.
- [Relay failover](../ozma-node/examples/ov_relay/README.md) uses a separate local topology and the same `reservations` module. It checks link, compute and storage contention, switches reservations after actual primary process termination, then revokes the grant. This ledger is single-owner and credits released capacity during replacement. Distributed consensus and overlap between old and new paths are outside its scope.
- `python3 ozma-video/motion.py /path/to/video_start-binary /tmp/opencode/new-motion-directory 45` exercises two continuously decoding clients on a shared 1080p stream. Append `60` to opt in to the experimental rate. It compares clean playback and deliberate rejection of one fragment every two seconds on the second client. The receiver requests an IDR using the existing control message and suppresses dependent pictures until recovery. Use the FFmpeg-enabled release fixture described below. Marker transitions and decoded counts do not measure physical presentation.

Native sessions retain their 30 fps default. To request a 60 fps ceiling, configure a named X11 source at 60 fps or higher, then select the experimental 60 fps Setup option or supply `quality: {max_fps: 60, max_bitrate_kbps: 2000}`. Admission uses the existing capture and encoder inventory for a single named SDR capture with default geometry. The quality receipt reports the applied ceiling; a compatible encoder must cover the source dimensions at 60 fps. Other profiles remain capped at 30 fps or lower. Older nodes may reject the new value. No separate capability exchange is required. At 60 fps the limiter may hold one early picture for up to 4 ms to absorb capture jitter. The motion report counts missing sequence numbers across capture, filtering and transport together; the marker rate counts adjacent changes when both markers were visible.
- [Persistent recording and authenticated delivery](interop/cdn/README.md) and [live WebRTC peer tests](interop/peers/README.md) are separate integration fixtures.

## Conference and distribution experiments

`publications` handles independent grants, simulcast selection and layered prediction dependencies. Create a separate publication per authority scope and source epoch. Install only authenticated grants. A grant's `first` fence must cover every prerequisite. `poll` can immediately return an authorized retained refresh. Check `current` before each fragment, and serialize revocation with dispatch. `finish` records whether a dependency is usable. No additional network handshake is defined here.

`distribution` plans one representation from current, authenticated site reports. Use `direct_ready` when current endpoint facts suffice; `Registry::plan` and `failover` can run independently. `permits` rechecks a planned path before sending. The planner estimates link cost and capacity. The caller owns live reservations, failure detection and report authentication. `retention` stores bounded, contiguous, linear encoded groups for authorized replay. An in-memory scope is an identity, never a credential. Enforce individual access windows before handing out frames, tick idle recordings and purge on revocation. `conference` uses explicit per-recipient permissions for gallery composition and sample-aligned mono mix-minus. It accepts decoded content only where the endpoint is authorized to transform it.

From the workspace root:

```sh
cargo test --offline --locked -p ozma-video --lib
cargo test --offline --locked -p ozma-node --lib transport::regional
cargo test --release --offline --locked -p ozma-node --features ffmpeg-avc --test video_start --no-run
python3 ozma-video/fanout.py /path/to/video_start-binary /tmp/opencode/fanout-new.csv 3
```

The regional regression forwards real AVC over pre-established pinned localhost QUIC links, forces a relay change at an IDR, tests revocation and decodes a retained group. The separate `fanout.py` exercises the existing native shared X11 path with simultaneous viewers on disposable Xvfb displays. Each additional client decodes four pictures; RSS and CPU cover the node and clients. These fixtures do not enable a network-facing SFU or CDN service. See [protocol fixtures](interop/README.md) for HTTP signaling, RTP, HLS and DASH checks.

## Native session startup fixture (Linux)

### Opt-in shared AVC

Set `OZMA_SHARED_X11_SOURCE` to the exact id of the sole configured X11 capture and enable `--x11-fast-start`. An invalid source configuration fails startup. Unset the environment variable and restart to disable sharing. The default is private pipelines. Only direct native view-only sessions with a named, unmodified SDR capture, default privacy/input/audio settings and no scene, setup or offline admission can participate. Principal, source, TTL and all other session fields except client ID and quality must match to share acquisition. Encoder reuse also requires identical quality. Individual session authority checks still run before fragment sends.

The first eligible viewer starts a pipeline. A later compatible viewer subscribes at the live edge with a separate assembler and decoder. Identical profiles share the encoder. When only quality differs (maximum frame rate or bitrate), each encoder independently samples a one-frame raw channel. Both consume immutable references to the same capture bytes. The X11 source publishes a sequence fence immediately before acquisition, after pacing. A subscriber skips older/in-flight pictures and waits for a fresh independent frame. No cached pixels are replayed. Buffered FFmpeg capture cannot establish that fence and uses separate pipelines. A four-picture encoded broadcast ring isolates slow subscribers, and a one-entry refresh channel coalesces pending requests. A lagging receiver skips to the next independent picture. A refresh can still raise bandwidth for all viewers. An encoder stops after its last viewer leaves; capture stops after its last encoder leaves.

```sh
python3 ozma-video/native_start.py /tmp/opencode/native-joins.csv 100 --shared
python3 ozma-video/native_start.py /tmp/opencode/native-isolation.csv 100 --isolation --hd
python3 ozma-video/native_start.py /tmp/opencode/native-mixed.csv 100 --mixed --hd
python3 ozma-video/native_start.py /tmp/opencode/native-conversion.csv 100 --conversion --hd
python3 ozma-video/native_start.py /tmp/opencode/native-budget.csv 20 --budget --hd
python3 ozma-video/native_start.py /tmp/opencode/native-phase.csv 100 --phase --hd
python3 ozma-video/phase_report.py /tmp/opencode/native-phase.csv
python3 ozma-video/native_start.py /tmp/opencode/native-parallel.csv 40 --hd --phase --parallel-start
```

`--shared` compares conventional FFmpeg (two pipelines) with native capture (one pipeline). `--isolation` holds native capture constant and alternates different principals (two pipelines) and matching principals (one). Every trial verifies a fresh first keyframe, an independently decoded source marker, continued delivery after the original viewer disconnects and final pipeline shutdown. Join times start before second-session creation and end at connection or decode, excluding virtual display readback. A new pinned connection is made for each client. No additional video negotiation is introduced.

From the workspace root with the pinned `sdk` checkout, protoc, FFmpeg with x11grab, Xvfb, xauth and Rust dependencies installed:

```sh
python3 ozma-video/native_start.py /tmp/opencode/native-start.csv 100
python3 ozma-video/native_start.py /tmp/opencode/native-hd.csv 100 --hd
xvfb-run -a -s '-screen 0 640x480x24' sh -c 'OV_TEST_XVFB=$DISPLAY cargo test --locked -p ozma-capture --lib persistent_cursor_pacing_and_fallback -- --ignored'
```

Use a new output filename. Each trial starts its own isolated two-screen Xvfb. The test creates a view-only session using the node backend and attaches `NativeSessionClient` to its pinned QUIC listener. It exercises the existing Hello/HelloAck, real X11 capture, OpenH264, video datagrams, bounded assembly and software decode without a separate video exchange. A test sink writes the output to screen 1 and checks the source marker by readback. It changes the source and requires a later decoded picture to reflect that change. Run only via this isolated fixture. No real user display, controller or physical scanout is involved.

`authorized_us` ends at offer creation. `connected_us`, `first_byte_us` (first video packet delivered to the client application), `assembled_us`, `decoded_us`, `displayed_us` (virtual readback) are cumulative from session creation. `changed_us` is the interval from first readback to detecting the changed source in decoded RGB. These times include same-host QUIC and setup but exclude test display and server creation. The two modes alternate order each pair. Every failure is recorded and fails the run.

The fixture enables the `ozma_video::startup` debug target. `capture_us` is the first source read, `convert_us` measures packed input to I420, and `encode_us` covers the remaining first software encode through access-unit extraction. These are durations, not cumulative timestamps. The encoder emits them for sequence zero. Do not add them to cumulative columns.

`--mixed` uses the same principal isolation control with a second viewer requesting 15 fps / 1000 kbps versus the default 30 fps / 2000 kbps. It checks both decoders over seven pictures each before disconnecting the first. `full_span` and `half_span` count source sequence intervals across those pictures, not measured bitrate or sustained fps. Counts cover both active clients and teardown. The fixture also records X11 fallback events.

`--baseline=/path/to/saved/video_start` alternates a saved release fixture and the current build with native capture, same principal and zero cache retention. Add `--candidate=/path/to/other/video_start` to use a second saved executable. Copy binaries outside the build tree before rebuilding. Both must support `OV_ZERO_BUDGET` and the current CSV fields. Add `--mixed` for separate encoder policies.

The native X11 path reads pixels directly from the validated GetImage reply and counts the first read against the first pacing slot. The encoder consumes a shared join refresh only on or after the requested capture sequence. Earlier recovery requests can still force a keyframe; a later viewer filters that picture and rearms its own request. Each viewer still requires a fresh independent picture and per-fragment authority.

`--phase` sweeps 20 permuted delays over one nominal 30 fps interval after the first screen change. Use multiples of 20 pairs. Each pair alternates matching and mixed profiles with zero retention. The test records actual delay and the elapsed time since the previous read dispatch (`read_phase_us`). This is a scripted phase sweep on a static screen after a change. Scheduler jitter affects the measured phase.

The fixture timestamps local `ozma_video::phase` events on a common monotonic clock. It matches the decoded sequence to the admitted encoder's independent picture. `wait_read_us` includes session setup through the first eligible read dispatch; `crossed_reads` counts reads crossed before admission. `skip_us` covers any further slots before the delivered picture. `read_us` includes blocking worker dispatch, X11 acquisition and packing. `raw_to_key_us` covers fanout, rate limiting, conversion, encoding and queueing. `delivery_us` ends at client assembly; `decode_us` ends at decoded output. These six durations sum to `join_decoded_us`. Connection time overlaps them. Trace parsing tests: `python3 -B -m unittest discover -s ozma-video -p test_native_start.py`.

`phase_report.py` validates each timing sum, then groups actual arrivals by quarter of a nominal frame interval. `post_wait_us` starts at the first eligible read dispatch; `post_read_us` starts at publication of the delivered raw frame. `above_16670us` counts how often an interval alone exceeded the entire warm decode target. These intervals overlap; do not add counts or percentiles.

`--phase --parallel-start` adds two opt-in arms using `with_parallel_avc_start()` after `with_shared_x11()`. OpenH264 0.9 initializes the encoder after reading the dimensions and before reading the planes. One scoped worker per process can convert the first real RGB24 picture concurrently. All plane access waits for conversion. The encoder retains its own prediction history. Busy slots, worker creation failures, cached conversion and unsupported layouts use the ordinary path. The fixture checks the number of successful overlaps against the encoder count. In these arms `convert_us` includes worker launch and `encode_us` measures remaining elapsed time after conversion, excluding overlapping setup. Compare end-to-end times across arms. Retest this behavior on OpenH264 updates.

`--conversion` holds native capture, principal and both AVC profiles constant, alternating per-encoder I420 caches and a shared cache. `converted` counts completed host conversions and `reused` counts calls served by an existing result, including waiters. Samples are taken during both viewers' overlap. No extra wire messages. Software AVC borrows the planes; VAAPI can share the same host preparation but still writes the surface to its FFmpeg sidecar. Hardware operation is not inferred from host tests.

### Native FFmpeg AVC (experimental)

Linux `with_x11_headroom(budget, limits)` after `with_shared_x11` adds process CPU time, resident memory, host `MemAvailable` and CPU/memory PSI checks to optional acquisitions. One registry thread samples every 40 ms. Unknown, busy, stale, reset or excessively separated samples leave delivery on the scheduled path. The sampler reads host-wide PSI `some` totals, not cgroup-specific pressure. CPU is measured in thousandths of a core. RSS and available-memory checks include one estimated extra surface pair. These are admission checks, not hard reservations.

Append `--load` to the churn command for scheduled, budget and live headroom arms (fixture: 600 millicores, 512 MiB RSS, 256 MiB minimum available, 100 per mille maximum stall fraction). `--denials` separately sets CPU or RSS allowance to zero. `queue_max`, `capture_max`, `resume_max`, `next_max` measure dispatch to blocking worker, worker through X11 packing, worker completion to raw publication and publication to next dispatch, respectively, in microseconds. The last interval includes pacing. `stalls` counts individual stages exceeding 100 ms. Load maxima are sampled at join requests and are zero when monitoring is disabled.

`SessionBackend::with_x11_join_budget(JoinBudget { ... })` after `with_shared_x11` enables guarded extra acquisition. `surface_bytes` covers one BGRX reply plus RGB24 payload (7 bytes per pixel); it is a per-read estimate, not an RSS cap. `spacing` limits accepted requests across the registry, even when pacing later selects a regular picture. Each active representation of the same acquisition must have a recent output within `freshness` and capture-dispatch-to-encoded-output time ≤ `max_age`. The eight-entry timestamp ring rejects missing or overwritten sequences. Unknown, stale or slow feedback selects scheduled capture. This uses observed latency and request spacing as load indicators; it does not measure free CPU or GPU capacity.

Append `--budget --zero` to the churn command for rotating four-arm comparisons. The fixture tests a 16 MiB per-read allowance, 300 ms spacing, 20 ms age limit and 100 ms freshness. The zero-byte control requires no extra reads or scheduling holds. The 30 fps limiter may compensate for jitter only within 30 source sequences after an actual extra acquisition.

For repeated admissions, build `cargo test --release --locked -p ozma-node --features ffmpeg-avc --test video_start --no-run`, then run `python3 ozma-video/churn.py /path/to/video_start-binary /tmp/opencode/new-churn-directory 10`. The runner creates the directory, alternating scheduled and immediate acquisition. Each four-second window keeps one 30 fps client decoding while 20 unique 15 fps clients join, decode a fresh IDR and disconnect. Each departure must leave only the original capture, conversion, encoder and delivery. The screen alternates black and white before each request. The harness checks both viewers' markers, sequence fences, independent decoder counts, isolation of extra reads and complete teardown.

`results.csv` stores one row per run; the raw traces stay alongside it. Times are microseconds. `age_p95` is incumbent read dispatch to decode; `gap_p95` and `gap_max` measure spacing of decoded pictures. `change_p95` starts at each request after paint and ends at the first incumbent decode of that marker from a post-request read. CPU covers node and clients during the window, excluding Xvfb; RSS is the process high-water mark. `pictures` counts decoded frames including repeats. `held` counts trace events for slightly early frames, including startup. With immediate acquisition enabled, 30 fps shared encoders can wait up to 8 ms for the existing admission window, then recheck cadence. Compare per-run percentiles separately from pooled percentiles. This short workload tests join interference and leaves sustained motion and hour-long soak qualification open.

For a matched comparison of serial OpenH264 playback and parallel encoder startup with FFmpeg playback, use `--hd --phase --receivers --parallel-start`. Use `--hd --phase --immediate` separately to hold both optimisations on and compare scheduled versus opportunistic acquisition for mixed-quality joins. Both commands require the FFmpeg development environment below.

`SessionBackend::with_immediate_x11_join()` after `with_shared_x11()` enables an extra acquisition only for a new encoder on an already live native X11 source. The queue holds one request; a sequence fence excludes in-flight content. When more than 8 ms remain before the scheduled read, the source can take one extra picture between regular reads. This threshold is experimental. A separate one-picture channel feeds waiting encoders only; established readers keep receiving scheduled pictures. Source sequences may therefore have gaps. The original deadline and per-encoder delivery limits remain in force. A long extra read can still delay the next scheduled acquisition. `extra_reads` counts additional pictures and `extra_used` checks whether the joining client decoded one. No additional negotiation is required.

Install matching libavcodec and libavutil development headers and shared libraries (tested with majors 60 and 58). For nonstandard locations set `OZMA_AV_INCLUDE` and the compiler's `LIBRARY_PATH`. Build `cargo build -p ozma-client --bin ozma-play --features ffmpeg-avc` and pass `--ffmpeg-avc` to `ozma-play` alongside its normal session arguments. Without the flag OpenH264 stays selected. The optional `ozma-avc-ffi` dependency isolates native calls from the safe Rust decoder crate. Only use this path for complete low-delay Annex-B AVC, in-band parameter sets, progressive 8-bit I420, even dimensions up to 1920×1080 and units up to 8 MiB. Errors invalidate prediction history. The decoder can resume at a new independent picture; ozma-play still exits on decode errors.

`python3 ozma-video/native_start.py /tmp/opencode/native-receivers.csv 100 --hd --phase --receivers` compares both decoders in the native session fixture. Both clients select the same provider in each trial. The runner verifies activation counts. Use `phase_report.py` on the CSV. This measures native QUIC assembly and decoding plus first-client Xvfb readback; the fixture does not time the standalone player or physical display.

### Independent AVC receiver probe

From the workspace root with FFmpeg development headers and libraries:

```sh
cargo build --locked --release -p ozma-node --example avc_receiver
cc -O3 -std=c11 -Wall -Wextra -Werror ozma-video/receiver_probe.c -o /tmp/opencode/receiver-probe $(pkg-config --cflags --libs libavcodec libavutil)
python3 ozma-video/receiver_probe.py "${CARGO_TARGET_DIR:-target}/release/examples/avc_receiver" /tmp/opencode/receiver-probe /tmp/opencode/receiver.csv 0 1
```

Omit GPU indices for software only. Each arm opens 20 independent decoders and replays 24 synthetic 1080p AVC pictures with moving colour regions and an IDR at 0 and 12. The Rust example writes a temporary local fixture with OpenH264's owned I420 output. The C probe accepts that fixture only. Every picture must be returned immediately at the submitted timestamp with identical active bytes. `cudaN` creates a device per run; `reuseN` retains only the device and reports its separate startup cost on stderr. Both require CUDA surfaces and include download and NV12 conversion. `cuvidN` is a separate decoder; delayed output disqualifies it. GPU indices use PCI order. First-picture cost is `open_us + decode_us` on sequence zero. Repeated open times in later rows are metadata. Packet preparation, oracle comparison, process launch, transport and display are outside the timer. Runs are sequential and unpaced. These probes do not change client selection.

The opt-in X11 registry uses `operations::Graph` to track capture → host I420 → AVC → per-viewer delivery. The registry checks authority and compatibility before reusing a live operation. Each child keeps its input alive. Registry entries hold weak references. `SessionBackend::shared_video_operations()` gives a local snapshot without session identifiers or pictures.

The registry defaults to zero retained cache payloads. Use `with_i420_budget(bytes)` after `with_shared_x11` to opt in. A two-entry cache reserves RGB24 plus even-cropped I420 for both pictures (18,662,400 bytes at 1080p). When full, new encoders convert directly without waiting. Active frames, provider allocations and queues are outside this limit. A match requires the same immutable input slice, sequence, timestamp and frame format. Conversion uses a fixed limited-range matrix selected by geometry. Include any future configurable transform in the key before enabling reuse.

`--budget` alternates zero retention and the fixture's explicit 64 MiB allowance. Direct conversions bypass cache counters, so `converted=0` in uncached mode. `cpu_us` measures process CPU time across both clients and the server during the seven-picture concurrent drain, `wall_us` its elapsed time, and `peak_kib` the process RSS high-water mark through that point. Xvfb runs separately. Background encoding can advance beyond the drained pictures. Each shared trial checks operation counts, reservation size and complete teardown.

The node's experimental `--x11-fast-start` / `OZMA_X11_FAST_START=true` defaults off. On Linux local, full-size, zero-offset BGRX screens it reuses one X11 connection and composites the XFixes cursor. Unsupported initial layouts, missing XFixes or startup timeouts fall back to x11grab with reduced probing. Waiting for a worker slot and the read each have a 20 ms startup limit (40 ms for at least 1920×1080 pixels), 250 ms thereafter, capped by the configured connection timeout. A failure after native playback starts stops capture to avoid switching to a different server. Up to two timed-out blocking reads can remain outstanding until X11 returns. Clear the flag and restart the node to restore standard capture. Loopback candidate scoping, grant checks and dropped-reference recovery apply in both modes. The fixture uses the existing native AVC implementation; no private OV10 messages or experimental codec selection enter deployed sessions.

The isolated cursor test uses an unavailable FFmpeg executable to require native capture, moves the pointer between opposite clipped edges for 60 frames and checks timestamps, pacing, stop and scaled-output fallback. Startup trials measure the entire opt-in policy, including possible fallback. Both fixture sizes use 30 fps. They do not establish 60 fps playback or physical scanout.

## Start on the first usable picture

The default `direct` probe has one authorized synthetic source, a forwarding relay and one viewer with a known lossless AVC profile. Start both pinned QUIC connections and the two workers concurrently. Generate the independent first picture immediately. Its descriptor opens the required control stream on each hop; no application greeting, codec offer, calibration run, graph install or presentation ACK intervenes. Reliable QUIC still performs its own handshake and flow control. No optional encoder is started. `startup` additionally requests a new independent picture halfway through on the same connections and workers. `pipeline` and `serial` explicitly opt into the older comparison experiments.

Ten 12-picture runs per size using `startup` and the `-O3` helper. Median request to first verified output, including both loopback hops:

| Size | Cold | Warm restart |
|---|---:|---:|
| 320×180 | 42.610 ms | 0.892 ms |
| 1920×1080 | 55.318 ms | 15.543 ms |

Cold timing starts in the Rust probe before spawning codec processes. Warm timing starts before requesting a fresh IDR, with established sessions. The viewer checks every decoded sample. This excludes physical capture, remote network delays, authorization and screen scanout. The probe orchestrates the roles in one process and waits for local verification before processing the next picture. The results do not establish production join latency.

`receiver.rs` adds a separate offline selector for calibrated, pre-encoded alternatives. `examples/calibrate.rs` demonstrates resource and quality policies on fixture CSV input. ELV1 labels are local to this experiment; the live loopback routes remain AVC and HEVC.

## Pipelined comparison

Use the build instructions below with `-O3` in place of `-O2`, then append `pipeline` after the frame count:

```sh
cargo run --release --locked -p ozma-video --features runtime-probe --bin video-loopback -- /tmp/opencode/ov-provider 1920 1080 240 pipeline
```

The pipeline generates synthetic samples in the AVC worker, passes decoded relay frames directly to x265, and returns only a peak error from each viewer worker. Before timing, the Rust oracle checks three pictures (ticks 0, 1 and 11) against the native generator and HEVC verifier. At widths of 1280 or greater the source requests four threads and the relay uses a four-thread x265 pool. This changes the AVC bitstream relative to the serial experiment. Two one-entry channels bound waiting work between capture, relay and playback; each stage can also hold work in progress. Both viewer confirmations still include full sample verification.

| 240 pictures | Total codec bytes | Peak error | p95 ms | Over 16.67 ms | Slots skipped |
|---|---:|---:|---:|---:|---:|
| 320×180 AVC | 416721 | 0 | 0.761 | 0 | 0 |
| 320×180 HEVC relay | 191423 | 8 | 1.977 | 0 | 0 |
| 320×180 HEVC with repair | 191423 | 8 | 1.734 | 1 | 0 |
| 1080p AVC | 4614675 | 0 | 8.704 | 1 | 0 |
| 1080p HEVC relay | 2116681 | 46 | 22.131 | 77 | 1 |
| 1080p AVC with repair | 4614675 | 0 | 9.600 | 4 | 0 |

Each comparison times two complete routes on matched inputs, then selects one for a third replay. HEVC must meet the p95 frame budget, skip no slots, stay within 48 sample codes and save bytes after reserving three copies of the first AVC keyframe (25,584 bytes at 320×180; 871,380 at 1080p). The reserve is a switching estimate and is excluded from transmitted bytes. AVC is the default even if it misses a deadline. This decision uses completed trials, so it cannot predict live congestion. The 1080p forwarding trial ran at 59.86 fps, including one late picture. Durations start at generation after pacing and end after both confirmations. Bytes exclude QUIC and control overhead.

For repair, withhold one access unit from B at the midpoint, retain its compressed bytes, and send it to B before the next dependent picture. A receives each unit once. B retains its decoder state. This exercises delayed delivery only; it does not inject network loss or test decoder eviction. The serial experiment below separately invalidates a reference.

Earlier 1080p runs intermittently hit the two-second source timeout, including in an isolated worker. Linux workers now request transparent huge pages be disabled per process. Subsequent measured runs completed; the underlying cause remains unconfirmed. These short loopback runs do not establish sustained 1080p60 or physical presentation latency.

## Serial control and build instructions

Linux experiment only. From the Ozma workspace, use FFmpeg 6.1 development headers and shared libraries with libx264 and libx265. The helper is a local process, outside the default Cargo build. Only pass a trusted helper binary.

```sh
cc -O2 -Wall -Wextra -Werror ozma-video/provider.c $(pkg-config --cflags --libs libavcodec libavutil) -o /tmp/opencode/ov-provider
cargo test --locked -p ozma-video -p ozma-media --features runtime-probe
cargo run --release --locked -p ozma-video --features runtime-probe --bin video-loopback -- /tmp/opencode/ov-provider 320 180 240
cargo run --release --locked -p ozma-video --features runtime-probe --bin video-loopback -- /tmp/opencode/ov-provider 1920 1080 12 startup
cargo run --release --locked -p ozma-video --features runtime-probe --bin video-loopback -- /tmp/opencode/ov-provider 1920 1080 120 serial
```

Local equivalent used `-I/tmp/opencode/ozma-motion/headers/usr/include/x86_64-linux-gnu -l:libavcodec.so.60 -l:libavutil.so.58` in place of pkg-config. Test dimensions must be even. Each run uses a generated YUV420p sequence, one source, one relay and two independent viewers in one Rust process, connected by three pinned loopback QUIC connections. Child processes hold persistent codec contexts. The probe uses reliable control and bulk for its private 26-byte descriptor and 60,000-byte chunks. No deployed session messages change. A shared HEVC encoding is sent to both viewers. Each sends a sequence/revision-bound confirmation. The window is one outstanding picture. The harness skips late pacing slots while preserving identical picture indices for comparison. A worker timeout aborts the experiment.

Baseline forwards lossless AVC. In the adaptive controls, after a quarter of the run the soft downstream target becomes half the recent AVC packet-size moving average. Crossing it selects the shared HEVC CRF 22 route until the encoder is withdrawn at three quarters. This is a policy injection, not measured link congestion. At halfway one viewer loses reference state: reject a dependent picture, retry with a fresh graph revision and key picture. The guard also withdraws HEVC after three consecutive over-budget presentations. A local oracle checks every decoded plane before confirmation (AVC exact, HEVC maximum absolute difference 48); it would not be available to a remote viewer. A failed viewer triggers a group retry. A viewer that already accepted the picture may see it twice.

| Mode | Size / pictures | Upstream bytes | Two downstream links | p95 ms | >16.67 ms | Max error |
|---|---|---:|---:|---:|---:|---:|
| Forward | 320×180 / 240 | 138907 | 277814 | 0.921 | 0 | 0 |
| Adaptive | 320×180 / 240 | 162041 | 218328 | 1.958 | 0 | 15 |
| Guarded | 320×180 / 240 | 162041 | 218328 | 1.957 | 0 | 15 |
| Forward | 1920×1080 / 120 | 523792 | 1047584 | 18.927 | 74 | 0 |
| Adaptive | 1920×1080 / 120 | 951087 | 1904830 | 51.877 | 106 | 35 |
| Guarded | 1920×1080 / 120 | 1309551 | 2732336 | 29.792 | 39 | 35 |

One local release run. Bytes are elementary payload including retries, excluding framing and confirmations. Time spans generation through both viewer confirmations, including the oracle and pipe copies, excluding pacing and initial worker creation. No physical display. The 1080p guard abandoned transcoding after three encodes but incurred an extra AVC refresh. 1080p60 failed. This prototype does not price keyframes ahead of switching, reserve GPU memory, discover hardware dynamically, or run the offline optimizer. No production deployment, remote authorization, browser compatibility or hour-long soak is claimed.
