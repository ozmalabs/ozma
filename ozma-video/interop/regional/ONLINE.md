# BO/BP: online regional competition

Run `/tmp/opencode/ov-peer/bin/python -B online.py` here. The script imports
the local `competition.py` workload and constants, runs refusal and recovery
checks, then replaces `/tmp/opencode/ov-online-results.json`. Requires PyAV
with libx264, libx265, libaom-av1 and libdav1d. Everything runs in one process.

## Measured run (PyAV 16.1.0)

36 consecutive synthetic 256×96 grayscale pictures, four viewers, 144 complete
receiver pictures. All UI regions matched exactly. The four-viewer cycle took
44.727 ms median, 54.792 ms p95 (nearest rank), 56.479 ms maximum. **All 36
cycles exceeded 33.33 ms**. No viewer missed the chosen 100 ms deadline. The
serial exhaustive search did not sustain 30 fps on this run.

| Viewer | Scope | Motion floor | Minimum measured luma PSNR | Motion winners |
| --- | --- | ---: | ---: | --- |
| a, b (each) | main | 32 dB | 35.820 dB | 28 AV1/46, 8 AVC/24 |
| c | main | 35 dB | 39.444 dB | 36 AVC/24 |
| d | private | 32 dB | 35.820 dB | 28 AV1/46, 8 AVC/24 |

608 encodes (144 exact, 176 AVC, 144 HEVC, 144 AV1), 400 candidate cache
hits and 255 per-viewer quality rejections. Of 288 delivered regions, 108
reused a winning object. Aggregate delivery cost was 54,083 bytes including
14,495 bytes of repeated winners. Sharing saves encoder work; every receiver
still needs its payload. Counts include a four-byte length per region and
exclude routing, authentication, mode metadata and transport. HEVC competed
but never won. Receivers used 128 exact continuations and 72 AV1 and 53 AVC
non-key packets.

## Method and boundaries

Use `--bounded` to retain the current eligible motion encoder and periodically try one alternative when more than 8 ms remains. The first choice is AVC/24 if available. Every sixth picture rotates a challenger; exact spatial fallback remains available when codec quality fails. This policy favors continuity and can miss smaller encodings. `--frames 600` extends either comparison; bounded results go to `/tmp/opencode/ov-online-bounded.json`. The exhaustive measurements above use the default 36 frames. These are unpaced single-process tests.

* The source generates only the current pair of 128×96 tiles. A supplied UI
  mask swaps sides every nine pictures. UI requires the exact mode: full
  refresh then zlib dirty rectangles. Motion also competes at CRFs 24 and 46
  for each supported codec (c supports AVC and exact only). Select the smallest
  eligible packet using current sender-decoded luma PSNR, peak 255. Ties use
  option order. No lookahead, future source queue, group flush or forced reset
  at mask changes. Every encode must immediately emit one matching packet and
  each decode one frame. Video uses neutral chroma, YUV420P, one requested
  thread, no B frames and nominal 30 fps timestamps.
* A trusted producer supplies one picture per scope per tick. The candidate
  cache lasts one tick and keys on scope, tile, mode/CRF and prior sender
  stream identity. Identical main/private inputs deliberately test isolation.
  Only a previously selected stream can continue; other modes start fresh.
  Each viewer decodes only winners into its own decoder or canvas. Verify
  against the sender decode before committing both regions together. A gap
  or failed delivery forces a fresh start for that viewer. Histories can
  diverge; compatible fresh starts can share again.
* A trusted grant operation issues random 32-byte bearer credentials for up
  to four viewers. Planning and delivery check identity, credential and scope;
  opaque pending tickets are single-use and expire at the next tick. Probes
  exercise substitution, replay, revoke/regrant, last-grant eviction, slot
  exhaustion, unavailable exact mode, high-floor fallback and simulated expiry
  with independent recovery. This assumes trusted local codec outputs and
  serialized calls. No external identity service, network, encryption,
  concurrent revocation, hostile packet handling or native memory cap is tested.
* Timing starts after source synthesis and includes context setup, candidate
  search, sender verification, authorization, receiver decode and stitching.
  It excludes post-delivery composite PSNR, reporting and file I/O. Checks
  use a common monotonic deadline before work, after selection and around
  delivery. Expiry drops the viewer picture; native calls cannot be interrupted.
  This is an unpaced software benchmark; timings depend on host load.
