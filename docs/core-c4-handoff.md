# C4: native presentation and focus handoff fixture

**Partial.** The integration fixture uses real loopback QUIC, the browser
scene hub and scene receiver, and the normal native H.264 capture, encode,
transport, reassembly and decode path. A test host publishes moving scene
placements, an existing synthetic capture provider supplies the video, and
the node records input in a fake sink. This qualifies the native focus
cutover at the sink and presentation preparation at the scene commit and
decoded-picture boundaries.

**Live follow-up:** one authenticated Chromium publisher retained its C3
`WindowRef`, scroll state, and moving picture across a sequential view-only
rebind from the native compositor to the Setup browser canvas. See
[the isolated fixture](../ozma-protocol/examples/browser-scene/README.md#live-window-continuity-c4).
With `--max-setup-sessions 2`, the view-only fixture also prepares the Setup
canvas while the native receiver is still producing usable pictures. A separate
[target-observed control fixture](../ozma-protocol/examples/browser-scene/README.md#target-observed-control-follow-up)
exercises the native focus operation against the same live workload.

## Cutover

- Two native sessions on one node can present in parallel. The replacement
  needs its own control grant and target-local consent. Its connection starts
  without input ownership while the original controls the target. A view-only
  session cannot acquire ownership and closing it does not release the owner's
  held state.
- The target-local `SessionBackend::transfer_native_focus` operation checks
  the expected owner, the named capture tracks and that the replacement has
  sent video from an opened capture and H.264 encoder. It checks the minimum
  negotiated presentation capability; a scene requirement cannot be met by
  video-only. The fixture checks scene resource readiness and decodes video
  before invoking cutover. Sent video is only a node-side prerequisite; the
  caller must check that the endpoint actually presents the expected content.
- Focus and input submission are serialized against the target sink. Transfer
  neutralizes held input before granting ownership to the replacement. Loss
  of the old connection after transfer cannot release the replacement's keys.
  The superseded session can still view but cannot inject input or regain
  authority by reconnecting. If the sink reports release failure, further
  native input on that backend is disabled.
- The failed scene attempt and successful video attempt in the fixture have
  different requirements. The scene attempt keeps the original receiver on
  its last complete revision while a resource is unavailable. The video-only
  attempt expressly permits loss of overlays and placement; it carries no
  accessibility tree, semantic action dispatch or scene-relative input
  transform. Focus transfer is explicit; the fixture has no automatic
  switching policy that would need dwell tuning.

## Remaining acceptance gates

| Requirement | Limiting evidence and recourse |
|---|---|
| Production mapping of application identity to media | The live fixture explicitly joins one dedicated X11 display, its browser scene feed, and the two media sessions to the same C3 window via registry bindings. `WindowRef` is not a wire identifier in the node scene hub, capture source, or offers. A production association would need an authoritative and scoped mapping; the node's shared hub cannot separate two publishers that reuse scene resource IDs or revisions. |
| Normal Setup control handoff | The target-local node operation below is covered by a normal Setup admission, consent, start and WebTransport test. The checked-in controller Setup UI does not yet orchestrate it, and this test uses synthetic pictures and a recording input sink. The separate Chromium evidence below still uses the legacy-session fixture. |
| Production and hardware input effect | The X11 capture provider supplies pixels. The production desktop path selects uinput or another configured sink; no production binding routes input to the fixture's dedicated Xvfb. The opt-in test injects **only KeyA** via an explicit XTEST sink; Chromium itself observes the events. Physical USB and target-observed pointer release remain unverified. Other input services such as legacy HID and VNC are outside this native-session fixture. |
| C0 latency budgets | The fixture stops at decoded pixels and scene commit state and reports probe acknowledgement, not a rendered app response. Gather the C0 30-trial distributions for first usable composited frame, handoff gap and input-to-present on the actual endpoints. |

## Target-local Setup input handoff

1. On a node started with `--max-setup-sessions 2` or higher, submit a fresh
   control Setup plan to `POST /api/v1/sessions/setup` as usual. In its
   `admission` object, add `"expected_input_owner": "<current-session-id>"`.
   This reserves a replacement for that owner; it does not grant focus. The
   standard admission budget applies, including the default one-session
   budget. Only one unretired control replacement can overlap the owner.
2. Approve the replacement on the target with the existing local consent
   route, then start and connect it with the normal Setup offer. The approved
   replacement streams as a viewer, even if the source disconnects. Check
   that it actually shows the intended workload. The node can check a matching
   named capture track, the Setup binding and video sent; it cannot verify
   the endpoint's rendered picture or its C3 `WindowRef`.
3. On the target, `POST /api/v1/local/consent/<replacement-id>/handoff` with
   `Content-Type: application/json`, a same-origin HTTP `Origin` matching the
   loopback node URL, and body `{"expected_input_owner":"<current-session-id>"}`.
   A `204` records successful cutover. The named source must still own input;
   the approved, connected replacement must have sent video. The target
   releases held input before assigning focus. The previous connection can
   keep viewing, but its later input is rejected and its disconnect cannot
   release the replacement's held input. If the sink fails to release, focus
   fails closed. Setup currently negotiates flattened video only.

`setup_handoff::locally_handoffs_input_between_normal_setup_connections` in
`ozma-node/tests/scene_reconnect.rs` drives the real node router and HTTP/3
listener using two node-issued Setup offers and a native WebTransport test
client. It decodes H.264 before cutover and observes input at the fixture sink.
It covers consent, unchanged admission limits, missing preparation, a stale
owner, a cross-origin request, key and button release, stale input rejection,
and loss of the source before and after cutover. It does not establish
Chromium canvas rendering, production capture and input effects, or any C0
latency budget.

## Executed evidence

```sh
cargo test --locked --offline -p ozma-session
cargo test --locked --offline -p ozma-node \
  --test quic_session --test scene_reconnect --test webtransport -- --nocapture
```

Session: **24 passed** (18 unit, 6 core-plan). Node: **17 passed** (10 QUIC,
2 scene, 5 WebTransport). In the passing handoff trial, the original scene
commit and decoded 640×480 picture were both observed by **192 ms** after
accepted start; the replacement decoded a 640×480 picture **733 ms** after
its connect started. Both streams supplied payload before cutover, and the
old stream continued afterwards. From cutover through delayed-event rejection
and the replacement's input acknowledgement took **600 ms**. The fixture did
not measure a rendered handoff gap or input-to-present latency; none of these
single-trial durations qualifies a C0 latency budget.

The existing C3 identity and controller native-session/Setup proxy checks
selected by `-k 'runtime or native_session or setup or rebind or legacy'` in
`test_app_identity.py` and `test_node_api_token_proxy.py` reported **14 passed,
394 deselected**.

## Live window evidence

Follow-up on `96005dc77`: Chromium 159 opened the pinned hybrid WebTransport
viewer after the isolated fixture granted its origin local-network access.
The target received both key transitions from the replacement; the old
session's input was rejected and both receivers had usable pictures at
cutover. A subsequent batch of 30 independent loopback runs passed all
functional assertions, with zero failures or timeouts. All 30 observed
rendered overlap, so the observed gap was 0 ms (p50, p95 and max).

| Browser send to changed canvas | p50 | p95 | Max |
| --- | ---: | ---: | ---: |
| Keydown | 325.35 ms | 395.5 ms | 1,337 ms |
| Keyup | 338.35 ms | 403.8 ms | 1,048.1 ms |

Both distributions missed the 150 ms p95 input-to-presentation target.
The batch did not measure accepted start to first usable frame, browser-to-native
handoff, or physical display latency.

After reducing X11 capture buffering and pacing drift, a follow-up batch
produced 30 browser result records and observed overlap in every run. The
launcher exited successfully in 29 of 30 runs; the remaining run produced a
result and its Rust handoff test passed, but the launcher returned nonzero.
The table uses only the 29 clean exits. Including the remaining record does
not change either p95.

| Browser send to changed canvas | p50 | p95 | Max |
| --- | ---: | ---: | ---: |
| Keydown | 163.8 ms | 227.0 ms | 301.2 ms |
| Keyup | 155.7 ms | 199.7 ms | 222.5 ms |

With FFmpeg rawvideo frame threading disabled, a new batch passed all 30
trials with clean launcher exits and zero observed presentation gap. A
separate 1080p30 Xvfb capture produced 90 frames without drops or duplicates.

| Browser send to changed canvas | p50 | p95 | Max |
| --- | ---: | ---: | ---: |
| Keydown | 106.25 ms | 160.4 ms | 196.5 ms |
| Keyup | 105.35 ms | 165.3 ms | 259.5 ms |

Both p95 values are still above the 150 ms target. Startup latency, reverse
handoff, and physical display latency remain unmeasured.

#### Where the latency accumulates

A separate diagnostic run matched the changed X11 pixel and captured frame
to the same video sequence at send, WebCodecs decode and canvas draw. These
traces ran under host load and include seconds-long stalls; they are diagnostic
samples rather than a breakdown of the 30-run acceptance distribution.

In trial 5, the target painted the marker 5.6/7.2 ms after its keydown/keyup
handler. The corresponding browser-bound frames arrived at the capture source
output another 303.6/367.9 ms later. Capture output to encoded send took
41.5/51.5 ms. Encoded send to browser canvas draw took 1.5/1.5 ms, and the
next canvas observation added 13.8/10.7 ms. The isolated input fixture's
per-event Python/XTEST helper took 24.0/14.7 ms before submitting each key.

The largest observed stalls are after the X11 pixel changes and before the
browser-bound frame leaves capture. The trace does not yet distinguish delay
inside FFmpeg or its pipe from capture-task scheduling and pacing. A separate
capture-only probe delivered a changed frame about 2 ms after resuming a
350 ms stdout-reader pause, so a slow pipe reader alone did not reproduce
the multi-second stalls.

A second trace instrumented the completion of the raw stdout read. Across
six matched transitions, the changed X11 pixel preceded completion of the
matching read by 12.2–1,101.5 ms (median 410.0 ms). After the read, capture
pacing and task wakeup added 32.4–53.3 ms (median 33.1 ms). The worst delays
were therefore upstream of that pacing step.

Pausing FFmpeg for one second in a capture-only probe reproduced a stale
frame burst: with output `-r`, it emitted 29 stale frames after resume.
Timestamp passthrough emitted none, with the changed frame arriving about
2 ms after resume. Both cases used the same 30 fps input and one rawvideo
output thread. This identifies one reproducible source of stale frames;
it does not establish the cause of every organic stall.

Removing the extra wait after a production X11 pipe read did not close the
gate. A fresh batch used one pinned executable throughout: 29 of 30 runs
passed, all with zero observed presentation gap. In the failed run, the XTEST
helper submitted the key release but the viewer did not observe the changed
canvas before its five-second timeout. The run did not trace the target pixel
or capture pipe, so the specific cause of that timeout is unknown.

| Browser send to changed canvas | p50 | p95 | Max |
| --- | ---: | ---: | ---: |
| Keydown | 116.8 ms | 467.5 ms | 2,013.5 ms |
| Keyup | 101.4 ms | 184.1 ms | 571.1 ms |

These are the 29 successful runs; the timeout is counted separately. The
median remains near 100 ms, but rare stalls still put both p95 values above
150 ms. This batch does not establish an improvement from removing the wait.

#### Root filesystem comparison

With the older observer that wrote every decoded frame, an interleaved
root-ext4/tmpfs comparison produced 9 clean root runs and 11 clean tmpfs
runs out of 12 recorded exits per arm. Successful root runs had
146.6/164.4 ms keydown/keyup p95; successful tmpfs runs had 161.6/167.0 ms.
The root failures occurred while waiting for initial or changed pictures;
the tmpfs failure waited for source release in the publisher. The runner
reported a shell error after the recorded runs and repeated the final root
trial, so treat these as diagnostic observations. Moving the working
directory alone did not establish a latency improvement or isolate the
effect of host-wide I/O pressure. The observer now writes RGBA snapshots
only when the verifier requests one.

The on-demand observer was then tested in a separate 30-run tmpfs batch:
24 clean exits and six failures, all in the first seven trials. Successful
runs had zero observed gap and keydown/keyup p95 of 161.4/1,197.2 ms
(medians 109.65/104.25 ms). Failures included missing browser or publisher
key observations and a publisher exit. The older paired batch overlapped
part of this run and host I/O pressure varied, so this was not an isolated
qualification of the new observer. It did not meet the latency target.

With the same pinned on-demand observer, a serial batch staged the fixture,
Chromium executables and profiles, snapshots, and logs on `/applications`
(ZFS). All 30 runs exited cleanly and observed presentation overlap (0 ms
gap). The host's pre-run full I/O pressure (Linux PSI, `avg10`) ranged from
52.02% to 71.33%. Chromium needed a short temporary profile path on the
same filesystem; an earlier long-path launch failed before measurement.

| Browser send to changed canvas | p50 | p95 | Max |
| --- | ---: | ---: | ---: |
| Keydown | 107.2 ms | 149.6 ms | 168.5 ms |
| Keyup | 102.4 ms | 164.1 ms | 168.2 ms |

Keydown met the 150 ms p95 target for this loopback configuration; keyup
missed by 14.1 ms. The run did not measure startup, reverse handoff, or
physical display latency.

Keeping one XTEST helper open per trial removed per-key Python startup while
retaining the same X11 injection and target assertions. The next serial batch
on `/applications` passed all 30 trials with zero observed presentation gap.
Pre-run host full I/O pressure (`avg10`) ranged from 37.11% to 72.17%.

| Browser send to changed canvas | p50 | p95 | Max |
| --- | ---: | ---: | ---: |
| Keydown | 105.8 ms | 147.9 ms | 175.4 ms |
| Keyup | 95.75 ms | 131.9 ms | 499.8 ms |

Both directions of the key transition met the 150 ms p95 input-to-canvas
budget for native-to-browser loopback handoff. Startup, reverse handoff,
and physical display latency remain unmeasured.

#### Bidirectional handoff and startup

A follow-up serial batch on `/applications` passed all 30 functional trials.
It observed usable pictures on both receivers at both cutovers and no
presentation gap. The fresh native return session showed the expected
composited overlay before cutover. Held input was released and the browser
could no longer inject input after the return.

| Loopback measurement | p50 | p95 | Max |
| --- | ---: | ---: | ---: |
| Browser start to first usable canvas | 1,364.9 ms | 1,412.4 ms | 1,703.9 ms |
| Native return start to first usable composite | 424.0 ms | 476.2 ms | 481.6 ms |
| Browser keydown to canvas | 100.2 ms | 127.3 ms | 138.7 ms |
| Browser keyup to canvas | 88.8 ms | 121.8 ms | 121.9 ms |
| Native return keydown to observed snapshot | 258.8 ms | 1,501.4 ms | 1,552.2 ms |
| Native return keyup to observed snapshot | 209.2 ms | 1,553.0 ms | 1,645.5 ms |

Both measured startup paths met the 2 s p95 budget. Browser input met the
150 ms p95 budget; reverse input did not. The reverse measurement includes
snapshot request, file I/O, and verifier polling; it does not isolate native
presentation latency. Initial native startup and physical display scanout
remain unmeasured.

In a subsequent serial batch, the native receiver measured from input send
to the first matching composited frame on its own monotonic clock. It
continued consuming video while waiting for the acknowledgement; snapshot
writes and verifier polling were outside that timing interval. The same
batch added initial native startup. All 30 trials passed the functional
assertions and observed no presentation gap in either direction.

| Loopback measurement | p50 | p95 | Max |
| --- | ---: | ---: | ---: |
| Initial native start to first usable composite | 356.3 ms | 370.7 ms | 377.7 ms |
| Browser start to first usable canvas | 1,343.0 ms | 1,425.0 ms | 1,531.6 ms |
| Native return start to first usable composite | 399.8 ms | 474.9 ms | 493.7 ms |
| Browser keydown / keyup to canvas | 109.0 / 87.8 ms | 139.2 / 122.9 ms | 160.9 / 135.6 ms |
| Native return keydown / keyup to composite | 136.9 / 133.5 ms | 171.1 / 149.8 ms | 177.5 / 154.0 ms |

All three startup measurements met the 2 s p95 budget. Reverse keydown
missed the 150 ms p95 budget by 21.1 ms. Physical display scanout remains
unmeasured.

After the session frame-rate limiter was changed to tolerate bounded capture
jitter, a fresh serial `/applications` batch again passed all 30 functional
trials with no observed presentation gap. Reverse keydown median improved
from 136.9 to 121.2 ms, but its p95 was 167.1 ms. Reverse keyup was 150.7 ms
p95. Both still missed the 150 ms p95 budget. Browser input remained within
budget (128.9/134.4 ms p95), and startup p95 remained below 2 s for all
three endpoints (370.2/1,538.9/493.6 ms). The slowest browser startup in the
batch was 4,442.4 ms; a separate smoke run took 11,360 ms and exceeded the
5 s startup timeout budget.

A same-sequence reverse trace on 2026-12-05 used Chromium 159 for both
publisher and viewer. The staged Openbox needed its packaged config and theme
paths before it could manage fullscreen windows. In the first successful
instrumented run, the changed keydown frame spent **231.8 ms** before capture
completed, **32.7 ms** encoding, **24.7 ms** from send to reassembly, **0.7 ms**
decoding and **40.2 ms** converting and compositing. The keyup frame spent
**72.1 ms** before capture, **30.9 ms** encoding and **38.6 ms** converting and
compositing. These two samples were collected during high host I/O pressure;
they identify the largest interval in that keydown, and do not establish a
stage p95 or qualify the gate.

Eight subsequent traced runs passed all functional checks. Across 16 reverse
transitions, input to capture completion varied from **5.1 to 75.4 ms**;
encoding took **29.1–30.4 ms**, decoding **0.5–1.1 ms**, and conversion and
composition **37.5–40.4 ms**. The slowest matched total was **145.3 ms**. Capture
was the largest variable stage; composition and encode were steady costs.
These instrumented runs do not replace the 30-trial acceptance batch.

In the same runs, browser connect returned **494–534 ms** after session start
and the node sent its first video frame at **790–851 ms**. The screenshot-based
verifier first observed a usable canvas at **2,541–2,983 ms**. That localizes
the extra time in these runs to the interval after the first send; it does not
yet distinguish delivery, decode/draw, and screenshot observation, or explain
the separate 11.36 s outlier.

In three follow-up probes, the browser's decoded-frame counter and neutral
input marker appeared together at **850–871 ms** after session start, while
the screenshot verifier reported **2,678–2,890 ms**. The marker alone does
not establish that the entire readiness check had passed. The live-control
verifier times readiness (dimensions, neutral marker, still and motion colors)
directly on the canvas, enforces the 5 s
budget against session start, and captures screenshot evidence separately.

The pinned, uninstrumented 30-trial rerun on `/applications` ZFS had **29
clean exits**, with zero observed gap in both directions on those trials.
Trial 5 failed the full canvas readiness check at the 5 s deadline. Successful
trials had startup p95 of **400.4 / 3,296.7 / 585.9 ms** (native/browser/return),
browser keydown/keyup p95 of **141.9 / 619.0 ms**, and reverse p95 of
**308.5 / 198.0 ms**. Host full I/O pressure (pre-run avg10) ranged from
31.91% to 64.61%. The direct canvas check did not close the startup or
input latency gate.

Six follow-up probes showed the first draw, neutral marker, and still image
at **761–864 ms**, but the old motion check passed at **2,533–2,630 ms**.
A captured first-frame image already contained cyan motion-dot pixels at
`y=100`; the verifier was only sampling `y=83`. Searching the dot's expected
vertical range for startup brought browser startup to **1,297.8 ms p95**
(**3,280.5 ms** max) across 28 clean runs of 30. Browser input p95 was
**133.1/135.6 ms**; native return input p95 was **188.2/161.5 ms**. Both handoffs
had zero observed gap in the clean runs. Trial 12 failed to open the X display
in Openbox; trial 13 passed timed canvas readiness but timed out at the
subsequent screenshot check, which still used the old scanline.

The launcher now keeps Xvfb initialized between clients, and the screenshot
checks use the same motion region as startup. The latter still checks dot
position and motion where required by the handoff tests.

The rerun passed **30/30** functional trials with zero observed gap in
either direction. Native/browser/return startup p95 was **362.6 / 868.5 /
476.1 ms**, and the slowest startup on any path was **930.0 ms**. Browser
keydown/keyup p95 was **133.2 / 121.5 ms**. Native return input still missed
the 150 ms budget, at **154.2 / 153.5 ms** p95. The batch used a pinned,
stripped binary on `/applications` ZFS; pre-run full I/O pressure avg10
ranged from 55.05% to 81.56%.

Writing native RGBA directly removed the intermediate RGB buffer and copy.
With that change, another pinned `/applications` batch passed **30/30**
functional trials with zero observed gap in either direction. Reverse median
keydown/keyup improved from **118.5 / 120.1 ms** to **99.3 / 101.6 ms**, but
reverse p95 was **197.6 / 157.7 ms**. Browser input p95 was **141.2 / 185.2 ms**.
Startup p95 was **371.5 / 940.6 / 485.3 ms** (native/browser/return), with an
overall max of **1,845.3 ms**. Pre-run full I/O pressure avg10 ranged from
44.58% to 56.37%. This batch meets the startup limits and does not meet the
input latency gate. The median improvement does not establish a reduced tail.

A subsequent 16-trial diagnostic correlated the target key handler's marker
style update with the exact changed frame at capture and at the receiver.
The run matched 26 browser transitions and 31 native-return transitions.
Browser keyup trial 11 took **170.9 ms**; **101.8 ms** was between the handler
and capture read completion, while transmit to canvas draw took **1.7 ms**.
Native-return keydown trial 7 took **571.7 ms**; **304.6 ms** was between encode
completion and the start of video send, and **90.6 ms** was between that send
and reassembly. Native-return keyup trial 11 also spent **55.7 ms** from send
to reassembly. Typical send-to-reassembly time for native was **0.37 ms**
(median across the matched sample). These traces show distinct slow stages.
The style update is not an X11 paint timestamp, and the duration after encode
does not distinguish an output queue wait from task scheduling or a previous
send. These diagnostic runs do not qualify the latency gate.

The follow-up matched all 60 transitions in 15 clean instrumented trials.
Browser keyup trial 1 spent **125.9 ms** between encoding and send start with
one older encoded frame ahead of it when it was queued. Once the sender ran,
the changed frame's send call took **0.05 ms**. Native-return keyup trial 4
had no encoded frames ahead of it, sent in **0.08 ms**, and then spent **86.0
ms** before the frame was reassembled by the native observer. These samples
do not support reducing encoded queue capacity as a fix for either delay.

With the encoder yielding when another captured frame was already queued,
the pinned `/applications` batch passed **30/30** functional trials with no
observed handoff gap. Native/browser/return startup p95 was **349.1 / 835.7 /
445.9 ms**, with an overall max of **1,501.3 ms**. Native return input met the
150 ms target in both directions (**134.3 / 132.8 ms p95**); browser keydown
also met it (**136.7 ms p95**), while browser keyup missed (**153.8 ms p95**,
**155.6 ms** max). Pre-run full I/O pressure avg10 was 42.53–62.78%.

The browser verifier then sampled changed canvas pixels on a 4 ms timer
instead of waiting for a display refresh. It retained the same pixel predicate
and five-second input timeout. The serial rerun with the **same pinned binary**
on `/applications` passed **30/30** trials with zero observed presentation
gap both ways. All four input transitions met the **150 ms p95** target:

| Path | Input keydown p95 | Input keyup p95 | Startup p95 | Startup max |
| --- | ---: | ---: | ---: | ---: |
| Initial native | — | — | 349.0 ms | 349.4 ms |
| Browser | 116.2 ms | 118.7 ms | 843.3 ms | 843.7 ms |
| Native return | 116.8 ms | 140.8 ms | 449.6 ms | 451.9 ms |

All startups met the 2 s p95 and 5 s timeout budgets. Native return keyup
reached 164.8 ms in the slowest trial; the input budget is a p95 criterion.
The software loopback timing gate passed. Pre-run full I/O pressure avg10 was
46.66–66.24%. Physical display scanout remains unmeasured.

The rerun after syncing with `main` used a newly built, pinned `8b85355bb`
binary and the same canvas predicate and sampling interval. It again passed
**30/30** functional trials with zero observed gap, but did **not** reproduce
the full timing pass. Browser keydown was **160.1 ms p95** (**160.6 ms** max),
above the 150 ms target. Browser keyup and native return keydown/keyup were
**126.6 / 134.7 / 130.2 ms p95**. Startup p95 was **350.6 / 870.1 / 447.6 ms**
(native/browser/return), and the overall max was **940.7 ms**. Pre-run full
I/O pressure avg10 ranged from 41.68% to 64.88%. The passing result above is
for the pre-sync binary; the current PR head has an open browser keydown gate.

An 18-trial post-sync diagnostic matched all 72 transitions to their changed
frames. It did not reproduce the slow keydown: the longest was **134.8 ms**,
including **30.4 ms** from input send to target handler and **72.3 ms** from
handler to capture read completion. Browser keydown send-to-draw after video
transmit was at most **2.8 ms**, and canvas observation added at most **2.7 ms**.
These instrumented trials do not replace a complete uninstrumented rerun.

An uninstrumented repeat used the same pinned `8b85355bb` binary as the
post-sync miss. All **30 trials** passed with zero observed gap. Browser
keydown/keyup were **126.5 / 146.6 ms p95**, and native return keydown/keyup
were **133.4 / 130.5 ms p95**. Startup p95 was **352.3 / 877.9 / 451.7 ms**
(native/browser/return), with a **2,437.5 ms** overall max. The repeat met
all software timing limits. The earlier keydown miss on the same binary
shows that the pass was not consistent across batches. Pre-run full I/O
pressure avg10 ranged from 47.44% to 65.03%.

A fresh pinned binary built from `647c1b6a7` passed **30/30** uninstrumented
trials on `/applications` with zero observed gap both ways. Browser input p95
was **127.5 / 130.7 ms** and native return input p95 was **131.0 / 132.9 ms**.
Startup p95 was **348.7 / 842.9 / 450.1 ms** (native/browser/return), with a
**899.4 ms** overall max. Browser keyup reached **163.1 ms** in the slowest
trial; all four input p95s met the 150 ms budget. Pre-run full I/O pressure
avg10 ranged from 56.13% to 66.99%. This qualifies the software timing gate
on that revision.

The next main-synced revision, `4af0eec0b`, did not pass. Its pinned
30-trial run used the controller and SDK from that checkout and had **25
clean exits**. Four trials failed before the publisher registered an instance;
one reached the five-second canvas deadline with zero decoded frames. The
clean trials showed zero observed gap. Browser input p95 was **147.3 / 143.4
ms**, and native return input p95 was **176.0 / 168.2 ms**. Startup p95 was
**438.4 / 2,860.9 / 503.2 ms** (native/browser/return). Pre-run full I/O
pressure avg10 was 33.62–59.24%. The earlier pass does not qualify this revision.

Ten follow-up diagnostics on the same binary logged publisher startup steps
and reported registration failures explicitly. All ten trials exited cleanly;
the publisher failure did not recur. This short diagnostic run does not
qualify the timing gate.

A full serial repeat on `/applications` verified the same `4af0eec0b` binary
by SHA-256 and kept the publisher startup logging enabled. All **30 trials**
exited cleanly and showed zero observed gap in both directions. Browser
keydown/keyup p95 was **130.4 / 123.4 ms**; native return keydown/keyup p95
was **135.2 / 136.1 ms**. Startup p95 was **361.1 / 872.9 / 451.6 ms**
(native/browser/return), with an overall max of **899.1 ms**. Pre-run full
I/O pressure avg10 was 48.66–69.63%. This run met every software timing
limit. The earlier 25/30 run on the same binary still stands; the repeat
did not establish the cause of its failures.

The software gate passed again on the C6-integrated runtime `6dc19e0ec`:
**30/30 serial trials**, with zero observed gap in either direction and no
startup timeouts. The stripped fixture binary was pinned by SHA-256 before
and after the run on `/applications` ZFS. Both browser roles used the staged
Chromium 159. An earlier launch used Playwright's default Chromium for the
publisher and was stopped after seven GPU-process crashes before registration;
those launches remain in the evidence directory outside the pinned batch.

| Path | Input keydown p95 | Input keyup p95 | Startup p95 | Startup max |
| --- | ---: | ---: | ---: | ---: |
| Initial native | — | — | 350.0 ms | 358.3 ms |
| Browser | 122.9 ms | 118.6 ms | 839.5 ms | 843.6 ms |
| Native return | 102.9 ms | 121.3 ms | 448.7 ms | 451.0 ms |

All input p95s are within 150 ms and all startup p95s are within 2 s, with a
5 s startup timeout. Pre-run full I/O pressure avg10 was 59.04–73.01%.
Evidence: `/applications/data/projects/ozma-c4-stage-isolated/c6-scoped-final/`,
including `qualified-publisher.log`, per-trial output and the binary checksum.
Physical display scanout remains unmeasured.

On the Linux loopback host (Xvfb 640×480×24, Openbox 3.6.1, Playwright
1.58.0 / Chromium 145.0.7632.6), one headed publisher sent authenticated
observations to `/api/v1/app-host/instances` and scene updates through a
loopback bearer-authenticating relay to `/api/v1/browser/scene/ws`. Both
receivers took real `x11` capture at 640×480 with the software H.264 encoder.
The native scene output included the exact composited PNG color as well as
decoded motion. The second receiver displayed the flattened capture using
the admitted C2 WebTransport offer and pinned certificate on a browser canvas.
The scope permits image and motion continuity; it does not require preserving
scene overlays as distinct objects, accessibility, or semantic actions.

The view-only run uses a local X11 wheel event. After the original
media session ended, the controller still returned the same logical window
and graph ID for the new binding. The captured pixels showed the same still
position and continued motion after retirement of the old binding. These
are native compositor buffer and browser canvas observations, not physical
display or input-to-present measurements. Sequential teardown introduces a
visible-picture availability gap; no C0 latency budget is qualified.

The checked-in launcher completed with these observations: `scroll` **0 →
120**, `placement` **144 → 24**, `scene_revision` **1 → 12**, and the host
`video_frame` counter **41 → 72** between the original and rebound registry
frames. The still's measured top was **144 / 24 / 24 / 24 px** in the
initial native, scrolled native, rebound browser, and later browser images.
The motion marker moved to **x=563 → 566 px** between the browser samples.
Native spawn to matched pixels took **1,982 ms**; browser connect to matched
canvas pixels took **1,411 ms**; native detach request to matched browser
canvas took **1,441 ms**. The last interval starts at a process detach
request, not the original receiver's last rendered frame.

Verification: the native node and `scene_rgba` built with `cargo build
--locked --offline`; `web/build.sh` built the WebAssembly client from this
revision. The live launcher completed in an `unshare -Urn` namespace. The
focused `test_app_host.py` and `test_app_identity.py` run reported **7 passed**,
including the Chromium host-publisher test.

## Live native focus evidence

The in-process backend uses the normal native QUIC and HTTP/3 listeners,
browser scene hub, H.264 X11 capture/encode, reference scene compositor and
WebCodecs canvas. Both sessions must reach `PendingConsent`; start is refused
before target-local, same-origin HTTP approval. Both receivers are bound in
the registry to the same running publisher's `WindowRef`. No generalized
focus API or production injection provider is added.

The replacement browser's pre-transfer KeyA is rejected by the target. The
original QUIC endpoint holds KeyA and the same running Chromium app changes
its visible marker. Transfer issues the neutral release, observed as a real
DOM keyup and a rendered color change. The still-open source then submits
KeyA again and receives `forbidden`; it causes no additional DOM event. The
browser's next keydown and keyup change the app and the browser canvas. The
publisher finishes with **2 non-repeat keydowns and 2 keyups**: exactly the
source press, transfer release, and replacement press/release.

Three clean isolated runs at 640×480, 30 fps and the backend's 2 Mbps
default ceiling produced the following software observations:

| Trial | Observed picture gap | Browser keydown → matching canvas | Browser keyup → matching canvas | Post-transfer source actions at target |
|---|---:|---:|---:|---:|
| 1 | 0 ms (overlap) | 550.3 ms | 536.7 ms | 0 |
| 2 | 0 ms (overlap) | 377.3 ms | 371.5 ms | 0 |
| 3 | 0 ms (overlap) | 494.8 ms | 517.3 ms | 0 |

The overlap value means the browser canvas already had usable pixels and the
native compositor continued to output fresh pixels before and after focus
transfer. It is not a sub-frame measurement or physical display timing. The
latency observer uses one browser clock at the input send call and at the
first animation-frame callback that reads the corresponding rendered canvas
color. The samples include the test sink's helper-process overhead. All six
input samples exceed C0's **150 ms** p95 target; no p95 is reported from three
trials. C0 still requires 30 successful trials per endpoint/direction and
accepted-start-to-first-usable-frame measurement; this control run checks
readiness but does not instrument that interval. The earlier view trials and
synthetic input acknowledgements cannot fill these gaps.

`cargo test --locked --offline -p ozma-node --test scene_reconnect` passed
both normal tests; three environment-gated tests were skipped in the normal
run. The new live test passed all three explicit launcher runs using the
WebAssembly client rebuilt at the integration base. Run outputs include
`result.json`, `node.log`, and the browser PNGs. During development, one
headed run lacked page focus and one render-loop run timed out waiting for
cutover; the fixture now verifies focus, yields while compositing, and uses
fresh directories for the recorded trials.
