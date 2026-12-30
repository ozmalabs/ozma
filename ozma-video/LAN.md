# Two-host AVC qualification

Use only an approved Linux sender and receiver on a private LAN. Build with
`cargo build --release --locked -p ozma-node --example ov_lan`. On the sender:

```sh
python3 -B ozma-video/lan.py target/release/examples/ov_lan RECEIVER_IP NEW.json --seconds 12
```

Requirements: compatible Linux binaries on both hosts, local Xvfb and xauth,
Python 3, an existing trusted SSH host key, batch SSH access, and a direct route
from the receiver to the sender's ephemeral UDP port. The harness accepts a
private IPv4 literal. It uses the current SSH identity. No package installation
or persistent service is required. `--fps 60` runs only the 60 fps pair.

The harness transfers the test executable over SSH, checks its digest and runs
it in a temporary directory. A disposable 1080p Xvfb screen contains a moving
white stripe. Each run uses a new native node, a 60-second view-only grant and
a freshly started viewer. The native offer and certificate go to the viewer on
stdin; **do not log sender stdout**. Media and refresh requests travel over
the pinned direct QUIC session. No input or audio is requested. Only the
synthetic screen should be used with this fixture.

Each rate runs clean and with deliberate first-fragment discards at the viewer.
The viewer requests a refresh and waits for a newer keyframe. Frame tuples are
`[sequence, elapsed_us, marker_x, decode_us, keyframe]`. Elapsed time starts at
the client connection request after receipt of the offer; startup excludes SSH,
process launch, and authority provisioning. Marker 1920 means absent. The test
measures decode, not scanout. No host clock subtraction is valid here. A clean
exit checks sender graph teardown; inspect failures and skipped sequences before
drawing conclusions about cadence. This is a synthetic LAN trial, not a WAN or
physical display qualification.

## Paired starts and source timing

Add `--fps 60 --pairs 100 --seconds 4` to run 100 independent pairs. The
viewer exits after its second session. Each session stops after decoding an
independent first picture. The seconds argument bounds setup and teardown
in this mode; it does not specify playback time. By default each request gets
a new sender process. Add `--both` to keep the sender process and disposable
X display alive for the second request too. Each session gets a new listener,
certificate, view grant, capture pipeline, encoder and decoder. The second
request starts only after the prior graph drains. The fixture sends no warmup
traffic. The first and second observations are always in that order.

`transport_us` measures local candidate selection through opening the QUIC
control stream. Subtract it from `connected_us` to estimate session setup
including Hello/HelloAck. These durations include local scheduling costs.
`--prepare-tls sender|viewer|both` exercises the configured TLS group locally
once per selected process before reading or issuing offers. It sends no
traffic and retains no exchange material. The default is `none`. Both peers
still perform the full pinned handshake and validate each grant. Preparation
is synchronous in this timing fixture only. The `tls_prepare_us` fields are
outside `first_us`; add both costs back for a serial comparison. Neither sum
includes process launch, SSH provisioning or physical display time. A prepared
first request cannot count as an unprepared cold start.

Use `--prepare-tls background` to start the same asynchronous, once-per-process
worker on both hosts and immediately continue. In this mode `tls_prepare_us`
is zero because there is no explicit wait. The worker can still compete for
CPU and provider initialization. The node starts it alongside service setup;
the native CLI starts it alongside controller lookup or certificate retrieval.
The fixture launches the receiver only after the offer arrives, giving the
worker little lead time. No direct dial waits for a preparation result.

`--incumbent` implies `--both`. Before issuing the second offer, a separate
local viewer with its own grant assembles the initial keyframe. The remote
viewer then joins that live encoder and receives a fresh independent picture.
The sender verifies that only one encoder started and that the graph drains
when both viewers depart. This is a join measurement. It excludes the cost of
establishing the incumbent; it must not be credited as cold startup.

`--established` extends that setup to twelve assembled pictures before the
second request, updating the stripe after each incumbent picture. The two
scenarios intentionally have different capture and encoder histories. Compare
them as separate workloads. Sender `join` is `[minimum_sequence, admission_us]`
for a resident admission, otherwise null. `keys` contains `[sequence, ready_us]`
at the shared encoder output. Join, keys and reads use the same local monotonic
origin. Missing observations must be reported as unavailable. Both observation
channels are bounded and optional; neither changes grant or cadence rules.

For shared 60 fps capture, the limiter can retain one early frame until its
admission window opens, for up to 9 ms on source sequences 0–5 and 4 ms
thereafter. A new viewer joining an older source does not restart that window.
This covers the transition from slower initial reads to faster repeated reads.
The 30 fps default and the post-admission acquisition fence remain unchanged.

## Overlapping first capture and AVC initialization

For a CPU-only comparison run `--fps 60 --pairs 20 --established --prepare-tls
background` twice with separate output files, adding `--overlap-capture` to
the second run. Repeat with `--prepare-tls both` to isolate first-picture cost.
`sender.overlap_count` records successful worker outputs, including the local
incumbent's first picture in the established case. The default is off.

`SessionBackend::with_avc_capture_overlap` applies to named shared 1080p60
RGB24 software AVC at 2 Mbps without a conversion cache or Setup admission.
One worker per process can enter OpenH264 initialization alongside capture.
The first published access unit must include SPS, PPS and IDR from the actual
input. If planes are absent after 250 ms or the sender disconnects, the worker
uses private scratch planes to finish the native call and discards the entire
context and output. If a slot is busy or no usable output arrives within 45 ms
of supplying planes, the ordinary encoder handles the original input. A timeout
can therefore add delay and duplicate computation. No preparation crosses a
session boundary. Established viewers still need a newly authorized picture.

## Experimental local MIT-SHM reads

Add `--shm` to compare Linux MIT-SHM 1.2 with the default core X11 GetImage
path. Use a disposable local Xvfb. The native fast path requires an exact
24-bit TrueColor screen, 32-bit BGRX layout and at most 1920×1080 pixels.
Each capture connection owns a server-allocated segment and private staging
buffer. After each fresh server reply, the reader copies the exact bytes
from the file descriptor, packs RGB and applies the usual cursor overlay.
No mapping or frame is reused across connections. This is not zero-copy.
If setup is unavailable the source can use ordinary GetImage; the `--shm`
harness rejects trials without sufficient completed segment transfers.
`shm_reads` may exceed `captures` when a transfer finishes during teardown.
This experiment adds a `shm_reads` field to `X11CaptureConfig`; callers
using struct literals should specify `None` for the default path.

## Isolated CPU encoding experiment

Compare `--rotate --fps 60 --grants 5 --seconds 10 --updates driven
--overlap-capture` with and without `--isolate-cpu`. The latter selects
`SessionBackend::with_isolated_cpu_avc` on the shared software path. One
dedicated thread owns the OpenH264 instance, with a single pending job and
an ordered refresh flag. Two concurrent isolated workers are allowed per
process; exhausted slots reject a new isolated pipeline. Idle threads exit
when their pipeline drops. The harness checks `cpu_workers: [1, 0]` (started,
still active) after drain. The experiment is off by default. Worker isolation
can increase scheduling cost and reduce delivered cadence under contention.

## Cadence and drop accounting

For 60 Hz rotations `--extended-hold` permits a single early picture to wait
up to 9 ms throughout the stream (default 9 ms for sequences 0–5, then 4 ms).
It leaves the admission deadline and tolerance unchanged. `--resume-dispatch`
sets `X11CaptureConfig::resume_on_dispatch` on the native path. When a
scheduled read finishes late, the next read is due one period after the last
dispatch or now, whichever is later. Missed periods never accumulate. The
default waits a full period after late completion. Both options are experimental.

`sender.stages` reports raw broadcast lag, pre-fence rejection, received and
held frames, cadence rejection, admission, encoder input overflow, completed
encodes, output overflow and suppressed dependent frames. Held frames are a
subset of received frames. Queue counters are collected after successful drain.
Compare captures to received frames only for a single reader. Residuals can
include unfinished operations at shutdown. `PipelineMetrics.frames_dropped`
remains the sum of `input_full`, `output_full` and `dependent_drops`.

## Native read timing and RGB packing

Use `--read-phases --fps 60 --rotate --updates driven` on Linux. The sender
requires a complete native trace; a buffered fallback cannot supply it. Each
`read_phases` row contains the source sequence and five sender-local offsets
in microseconds: worker entry, image available, RGB allocation complete, RGB
packing complete and worker completion. Pair these with `reads` dispatch and
return offsets. Image time includes connection setup on first use, request
submission, waiting and copying. Allocation measures `vec!` creation; first
touch can also cost time during packing. Cursor time includes reply cleanup.
Keep traced runs to five grants of at most 25 seconds to stay within the
fixture's 2 MiB report limit. The trace channel holds at most 18,000 rows.

`read_scheduling` records `[sequence, [cpu_ns, runnable_wait_ns]]` from the
worker's Linux `/proc/thread-self/schedstat`, or `[sequence, null]` when
unavailable. These samples span the entire worker call. They cannot localize
CPU time to a particular stage, and the two extra reads add measurement cost.

`--rgb-rows` enables `X11CaptureConfig::reuse_rgb_rows` (default `false`).
Only adjacent, byte-identical BGRX rows within this acquisition reuse packed
RGB. The cursor is applied afterward. Compare with the same traced workload
without the flag. The moving stripe is particularly favorable for this test.

## Direct native X11 to software AVC

Compare `--fps 60 --rotate --grants 5 --seconds 25 --updates driven
--read-phases --overlap-capture --extended-hold --resume-dispatch --isolate-cpu`
with and without `--direct-bgra`. This selects a named software-only pool via
`with_shared_avc_provider` followed by `with_direct_x11_bgra`. It requires
core X11 capture without `--rgb-rows` or `--shm`. The default remains RGB24.

The direct path validates the owned GetImage reply, makes each unused byte
opaque, composites the cursor in BGR order and slices off the reply header.
OpenH264 conversion reads BGRA directly into I420. The packing phase now
measures alpha normalization. No full RGB24 intermediate is created on native
reads. Raw storage at 1080p rises from 6,220,800 to 8,294,400 payload bytes
per in-flight picture. The optional two-entry input and I420 conversion cache
requires 22,809,600 payload bytes. Consumers requiring RGB24 should retain the
default pool. A declined format request leaves the original format intact.
If initial native capture falls back to FFmpeg after selecting BGRA, the
adapter expands RGB24 into opaque BGRA to preserve the declared format. Such
fallbacks cannot produce the native read trace required by this trial.

## Experimental XDamage capture

Use the direct BGRA rotation above with `--sparse-paint` to erase only the
previous stripe before drawing the next one. Compare that control with the
same command plus `--damage`. Omit `--sparse-paint` for a dense repaint test.
Use a disposable, trusted local X11 display. The experiment assumes accurate
server damage reporting and stable root geometry. No damage optimization is
enabled by default.

`with_x11_damage` requires a matching software BGRA pool and an explicit
history allowance of 8,294,432 bytes per source. The connection retains one
cursor-free reply. It subtracts damage before requesting the bounding box,
updates that history, and applies the current cursor to a separate output.
Each new admission requests a full read under the capture fence lock. The
first picture, every 120th sequence and boxes larger than half the screen
also use full reads. Four consecutive large updates discard history and
select ordinary reads for 60 acquisitions; resumption requires a new full
baseline. Extension failure selects ordinary full reads for the connection.

`damage_reads` rows are `[sequence, pixel_count, reason]`. The byte metric
counts successful X11 image payloads only. Region requests, cursor traffic,
local copies, I420 conversion and AVC transmission are separate costs. The
encoder still receives a full picture, including for unchanged content.

## Incremental software I420 conversion

Add `--incremental-i420` to the `--damage --sparse-paint` trial. Compare
against the same damage-enabled command without this option. Use a named
1080p software BGRA source with trusted XDamage and an explicit 3,110,400-byte
allowance per encoder via `with_incremental_i420`. The existing conversion
cache takes precedence. This option is off by default.

The encoder retains one private I420 picture. It updates chroma-aligned cells
covering root damage plus previous and current cursor bounds, merging overlaps.
Missing metadata, a different baseline, an invalid rectangle, or any skipped
sequence forces full conversion. Every full acquisition (including viewer
admission) creates a new baseline identity. A full I420 picture still goes to
OpenH264. The identity is local metadata and conveys no access rights.

`sender.i420_events` rows are `[sequence, mode, luma_pixels, elapsed_us]`.
The modes are `full`, `patch`, and `reuse`. Counts describe areas covered,
including repeated rows copied within a picture. First-picture timing can
include concurrent initialization and encoding. An unchanged root can still
require cursor conversion. One final conversion may complete during teardown.

## Offline receiver delivery comparison

Run `cargo run --release --locked -p ozma-node --example ov_delivery` on
each host independently. This synthetic monochrome probe opens no transport
or display. It tests 72 pictures with held content, moving edges, a small
mark, skipped deliveries at 18 and 49 and a new history at 37. `exact` and
`bounded` minimize eligible payload; `continuous` prefers an eligible active
AVC stream. `corrected` and `lossless` additionally consider AVC with
presentation-only luma corrections at error limits 12 and 0 respectively.
Each correction run contains a little-endian u32 offset, u16 length and
replacement byte. The decoder retains its original prediction state.

Candidate ceilings are 65,536 payload bytes and 150 ms at 10 Mbit/s. The
probe evaluates alternatives offline using local decode measurements. These
ceilings exclude search, framing, transport, feedback and presentation.
The fixture assumes identical AVC decoding and checks the selected maximum
error independently. Production use requires a scoped authenticated envelope,
verified decoder compatibility and feedback. No live session uses this format.

`compact` and `compact_exact` use limits 12 and 0 with a byte budget equal
to the unused portion of the AVC candidate allowance. The smaller eligible
packet wins between flat runs (tag 0) and repeated rows (tag 1). Row groups
specify first row, repeat count and run count as little-endian u16 values.
Each run gives column and length (u16), then one replacement byte. Adjacent
rows share a group only for identical correction lists. An empty packet
requires no edits. The caller supplies plane dimensions and packet length.
All records are checked before writing. `cargo test -p ozma-node --example
ov_delivery` also checks independent Y/U/V reconstructions on a 320×180
NV12 gradient sequence using two software decoders.

## Synthetic corrected colour over QUIC

```sh
cargo build --release --locked -p ozma-node --example ov_colour
python3 -B ozma-video/colour.py target/release/examples/ov_colour trial.json \
  --bind 192.168.40.215 --viewer 192.168.40.19
```

Omit both flags for loopback. Use only a trusted test host with a known SSH
host key. The runner passes the ephemeral certificate pin and one-use nonce
over stdin; launching the publisher directly prints this private offer.
Media uses a dedicated pinned QUIC connection and its reliable control stream.
The fixed fixture sends 72 ordered 1080p synthetic NV12 pictures with AVC
keys every 18 pictures. Each record carries a big-endian sequence, key flag,
AVC length, SHA-256 of corrected Y/U/V, AVC bytes and three correction packets
with little-endian u32 lengths. AVC and corrections share a 512 KiB budget.
The receiver independently checks the digest and synthetic target. Maximum
Y/U/V errors are 0/0/0 for the first 36 pictures and 12/6/6 thereafter.

Sender rows: `[sequence,key,avc_bytes,correction_bytes,correction_encode_us]`.
Viewer rows: `[sequence,max_errors,apply_us,ready_us_since_grant_send]`.
One final report returns after verification. The trial is unpaced and includes
fixture work. No production session, loss injection, display or audio is used.

## Overlapping session handoff

`--rotate --fps 60 --seconds 25` runs a single 75-second window. Add
`--grants 5` for 125 seconds. The supported range is 3–8 grants. In this
mode `--seconds` is the interval between grants (4–35 seconds). The synthetic
publisher issues distinct 60-second view-only grants at intervals on
one pinned listener. Offers travel through the same trusted provisioning
pipe; media stays on direct QUIC. Each new session establishes a separate
connection and decoder. The receiver continues decoding the old stream until
the successor produces a visible independent picture, suppresses sequences
already emitted, and closes the old session. Both close tasks must finish.
The sender requires one join per replacement, one encoder, all sessions terminal and an
empty media graph. Failure aborts the test; no expired grant is extended.

`handoffs` records `[minimum_sequence, sender_admission_us]`. Each viewer
`switches` row is `[successor_key_sequence, request_to_decode_us,
last_output_sequence, last_output_to_key_us]`. A key may duplicate a picture
already emitted by the old decoder. Measure continuity between the surrounding
unique output sequences using `frames`. This exercises explicit replacement
grants in a controlled harness. It does not enable automatic renewal in the
product or prove a physical display deadline.

### Native client API

The rotation receiver uses `ozma_client::handoff::AvcHandoff`. Construct it
with the first connected `NativeSessionClient`. Drive `recv()` while obtaining
a replacement through the authorised provisioning path. Once connected, pass
the replacement to `stage()` and continue `recv()`. Present only pictures with
`emit == true`. A successful switch is indicated by `switched`, including when
the previous connection already emitted the same sequence. Call `close()` to
finish transport teardown. Treat receive errors as terminal.

This API accepts one named SDR capture, view-only access, matching publisher
certificate and identical session specifications with distinct session IDs.
The application must verify that both offers refer to the same continuous AVC
publication, enforce its own admission and handoff deadlines and start a new
receiver after a source sequence reset. The receiver converts each session's
absolute expiry to a local monotonic deadline; keep host clocks synchronised.
Stage only after first decode and completion of any prior graceful close.
No additional negotiation messages or automatic grants are introduced.

### Publisher update timing

For a matched pair run `--rotate --fps 60 --seconds 10 --updates observe`
and repeat with `--updates driven` and a new output path. Both modes use
the same synthetic painter. After submitting each stripe, the painter waits
for a reply to a subsequent X request on that local connection. `updates`
records `[tick, stripe_x, confirmed_us]` using the same monotonic origin as
`reads`. The reply confirms processing of prior requests. It gives an upper
bound on when the draw completed; it cannot identify the exact instant at
which a different X connection observed those pixels.

Only `driven` attaches `SessionBackend::with_x11_updates` to the named pool.
The publisher calls `send_replace(Instant::now())` on a local Tokio watch channel after
confirmation. Native Linux capture consumes pending notifications at dispatch.
At a scheduled slot with no new hint it can wait until 7 ms past that slot,
then falls back to a regular read. If the pending hint was already older than
one frame period minus 6 ms at the slot boundary, it can wait for one newer
hint within the same deadline. The initial capture and extra join reads
never wait for a hint. Disconnecting the publisher removes the extra wait.
The receiver sends no feedback to the painter. Hints do not raise the admitted
frame rate or confer access to any source. This opt-in path requires a cooperating
publisher; a generic desktop does not supply these notifications automatically.

## Local provider comparison

### Persistent NVIDIA context (optional)

Build the receiver first without extra dependencies, keeping a separate copy
of `ov_lan` when hosts have different libavcodec ABIs. On the Linux sender,
build `cargo build --release --locked -p ozma-node --features resident-nvenc
--example ov_lan --example ov_avc_cost` with matching libavcodec and libavutil
headers and libraries. `OZMA_AV_INCLUDE` can name a nonstandard include root.
The encoder requires FFmpeg's `h264_nvenc` and a compatible driver. Run the
offline test with `ov_avc_cost resident:0 resident:1 cpu`. For direct LAN use:

```sh
python3 -B ozma-video/lan.py SENDER_BINARY RECEIVER_IP NEW.json \
  --viewer-binary VIEWER_BINARY --rotate --fps 60 --seconds 5 \
  --grants 5 --updates driven --provider resident:0
```

Repeat for `resident:1` and `cpu`. The harness records both executable digests
and checks the temporary viewer copy on the receiving machine. A worker thread
owns one libavcodec context for the lifetime of an encoder. A forced IDR uses
the next eligible frame and retains the context. The encoder uses CBR with a
one-picture VBV, no B frames, no lookahead, and low-delay output. The worker
rejects a packet with unexpected PTS or a forced IDR lacking in-band SPS/PPS.
The channel holds one pending job. A deadline stops waiting for the driver;
a blocked native call cannot be forcibly cancelled by dropping the worker.
Cold initialization, quality and device capacity must be measured separately.
The optional feature changes no default provider ranking.

### Experimental CPU startup with measured GPU selection

Use the `resident-nvenc` build above and `--rotate --fps 60 --seconds 5
--grants 3 --updates driven --provider auto:0`. Repeat with `auto:1` or
`auto:unavailable` (an out-of-range slot for testing the CPU path). The
configuration is scoped to one named shared X11 pool and the 1920×1080
RGB24, SDR, 60 fps, 2 Mbps profile. Existing compatible shared encoders
continue to serve new viewers. Each newly created encoder starts on OpenH264.

After the first CPU encode the node runs at most one synthetic nine-picture
trial on the selected ordinal. A blocking worker runs the paired measurements
so synchronous CPU encoding and error calculations stay off the live async
executor. The three-second budget includes queue time; late results are
discarded. Native calls already in progress may outlive the budget. Each ordinal has
one process-local adaptive slot, retained until the native worker releases its
context. Explicit providers have separate admission. The probe checks decoded
marker positions, including an independent forced refresh within 16.67 ms.
The probe feeds the same nine RGB stripes to independent OpenH264 and GPU
encoders. Each stream is decoded locally, with fresh decoders for the first
and forced keys. `auto_probe` rows contain `[sequence, cpu_us, gpu_us,
cpu_bytes, gpu_bytes, cpu_luma_sse, gpu_luma_sse]`. The last two fields sum
squared luma errors over all 1920×1080 pixels against nominal black 16 and
white 235. GPU promotion requires each picture's mean squared error to be at
most 4 and at most 1 above CPU. The GPU byte ceiling is 41,667 for the probe
(nine pictures at the target rate plus one picture of burst allowance).
The median of seven GPU inter pictures must be at most 12 ms and more than
10% faster than both the paired CPU median and the first 15 live CPU inter
pictures' median. These experimental thresholds assess a synthetic stripe;
they cannot establish general scene quality or colour fidelity. No trial
picture enters the viewer feed.

`--provider auto:fault` selects the same trial as `auto:0` and injects an
encoder error on the next input after 120 successful live GPU pictures. The
harness requires all 120 live GPU publications, the fresh CPU key at the
`auto_fault` source sequence in both traces, and a later handoff. This simulates
an encode failure without resetting or disconnecting physical hardware.

Promotion and fallback force an independent picture. A GPU failure or 25 ms
timeout retries the same input on CPU. Three consecutive encodes above 16.667 ms
return to CPU on the next picture. No further promotion is attempted on that
encoder. These limits are experimental and do not guarantee a display deadline.
`auto_events` is a bounded local trace `[sequence, provider, keyframe, encode_us]`;
`auto_decisions` records `[reason, cpu_median_us, gpu_median_us]` with zero for
unavailable measurements. `auto_events` includes only outputs observed at the
shared publication boundary. `auto_unpublished` retains any completed encodes
discarded before that boundary, including during shutdown. The harness waits
for slot release after graph drain.

### FFmpeg process and software controls

Build `--example ov_avc_cost` alongside `ov_lan` in `ozma-node` for the native
adapter comparison. Run `ov_avc_cost cpu cuda:0 cuda:1` on a Linux NVIDIA host
or `ov_avc_cost cpu /dev/dri/renderD128 /dev/dri/renderD129` on an approved
VAAPI host. Use only device indices available in the process's CUDA namespace.
Each route encodes 60 unpaced synthetic RGB24 pictures at 1080p, 60 fps PTS
and 2 Mbps. Rows are `[sequence, encode_us, decode_us, bytes, idr, forced]`;
requests at 15 and 45 include the cost of restarting the hardware process.
The benchmark uses a fresh decoder on every IDR. Inspect `verified` for every
route; the command preserves partial results on a provider error. The separate
`ov_provider /dev/dri/renderD128` or `renderD129` test exercises 30 NV12 inputs,
normal decoder buffering, independent IDR decoding and final flush.

To exercise an explicit provider on a live sender, use `--rotate --fps 60
--seconds 5 --updates driven --provider cuda:0`, then repeat with `cuda:1`
and `cpu`. This is a local qualification override on a single shared capture
pool. No automatic NVIDIA preference is installed. `AvcProvider::build`
defers FFmpeg launch until first encode; hardware process startup and forced
refresh can exceed interactive deadlines. Check the longest output interval
as well as switch latency: a delayed replacement key may already have been
emitted by the incumbent when the successor finishes decoding it.

The handoff decoder requires low-delay AVC without B frames. It drains a
single pending picture when OpenH264 buffers that access unit. The regular
decoder interface retains its normal reordering and end-of-stream behavior.

Run `python3 -B ozma-video/interop/regional/lan_providers.py` on each approved
Linux host with FFmpeg. It generates the same 12-frame 1080p YUV source on
each host and exercises CPU AVC, up to four VAAPI render devices and up to two
CUDA device indices. A hardware pass requires matching the software decode of
that provider's stream byte for byte. Compare source hashes before inspecting
results. The measurements include starting FFmpeg for each operation. They are
neither per-frame latency nor evidence of equivalent rate-distortion behaviour.

For motion runs, sender `reads` entries are `[sequence, dispatch_us, ready_us]`
and `paint_flushes` entries are `[stripe_x, flush_us]`, relative to a sender
clock origin. The bounded observation channel drops telemetry on overload.
Flush means X requests were submitted; it does not establish presentation.
`--aligned` shifts the synthetic paint timer once to fall midway between
nominal capture starts. This tests phase sensitivity and does not alter the
production capture schedule. Never subtract the sender and viewer clocks.

`reverse_lan.py BINARY SENDER_IP NEW.json --fps 60 --seconds 12` runs the
synthetic publisher on the trusted remote Linux host. The remote host must
have Xvfb and permit the direct incoming QUIC session. A failed route is
recorded without changing firewall settings or tunnelling media through SSH.
