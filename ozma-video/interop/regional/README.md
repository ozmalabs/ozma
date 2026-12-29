# BF/BI regional competition fixture

From this directory run `/tmp/opencode/ov-peer/bin/python competition.py`.
Requires PyAV (tested with 16.1.0) with libx264, libx265, libaom-av1 and
libdav1d. Writes `/tmp/opencode/ov-regional-results.json` on success. No network,
publisher, camera, external media or runtime service is involved.

## Assumptions

* One synthetic 256×96 grayscale picture at nominal 30 fps, two fixed 128×96
  regions. The known UI and moving texture swap sides every six frames for
  four consecutive groups. The application supplies the UI mask. Each group
  starts fresh; inter prediction and patch state persist within the group.
  Selection buffers six frames, flushes the encoders and evaluates decoded
  candidates offline. This does not test real-time scheduling or latency.
* Each region competes independently: AVC, HEVC and AV1 at CRF 24 and 46
  (codec-specific scales), plus a full grayscale refresh followed by zlib
  dirty bounding rectangles. Exact packets carry four one-byte x/y/w/h
  fields; all sizes include an assumed four-byte length per packet. Routing,
  timestamps, transport and per-viewer overhead are excluded. Inputs to the
  decoders are trusted local encoder outputs.
* Choose the smallest eligible output. Require pixel equality on UI and a
  minimum **worst-frame luma PSNR** on motion (peak 255): 32 dB for a/b/d,
  35 dB for c, which supports only AVC and exact updates. Decode winners
  independently for every viewer, verify both regions, stitch in display
  order and measure full-picture PSNR. `exact` represents zero squared error.
  Timings cover encoding only and vary with machine load.
* A single trusted producer assigns immutable content to each scope/group/tile.
  Encoder configuration is fixed per mode and CRF. Within a group, a/b/c
  share eligible encoded bytes; d has a different scope even for identical
  pixels. Grants and pending selections are in-process state. Delivery checks
  the viewer and consumes the selection once. Revoke b before group 2 delivery,
  test stale access after regrant, and retain a's access. Evict private outputs
  on last revocation. Already delivered data cannot be recalled. No distributed
  authorization, concurrency, encryption or persistent cache is modeled.
* `LIMITS` caps active grants, per-group encoder jobs, retained entries,
  accounted packet bytes and aggregate bytes per viewer per group. Exhaustion
  rejects work or delivery; zero-limit probes exercise each refusal. These are
  logical limits, excluding native codec memory, scratch space and CPU time.
  The report counts candidate hits separately from identical winning objects
  checked for a/b. Results describe this workload only.
