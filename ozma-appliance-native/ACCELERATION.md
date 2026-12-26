# Hardware acceleration qualification plan

The interactive GPU path has been exercised on the 65U7SAU. This plan uses the local backend code,
[FRAMEBUFFER.md](FRAMEBUFFER.md), [VIDAA.md](VIDAA.md), [KVMA.md](KVMA.md),
[KVMA-PORTABLE.md](KVMA-PORTABLE.md) and [RESPONSIVENESS.md](RESPONSIVENESS.md).
Host tests cannot establish driver behavior, vendor ABI compatibility, hardware
offload or physical input-to-panel latency.

## GPU trial · 27 December 2026

A temporary launcher dropped privileges to UID/GID 311 and hardware groups
3010, 3013, 3015, 3016, 3037, 3038 before exec. The vendor logged a
`/dev/user_irq` permission warning; no permissions were changed. `RequestFocus`
returned success and the window reported opacity 255. The Mali-G57 GLES3 shader
uses integer coordinates to match the 720p to 1080p software scale. Eight
sampled first-frame RGBA values matched. The EGL texture persists across
swaps; only changed regions need uploading. Each draw covers the entire output.

Use `OZMA_PRESENTER=cpu` or `egl` with `--bench-ui examples/pages.json`,
`OZMA_EGL_VERIFY=1` for first-frame checks, `OZMA_DFB_STATS=1` for per-stage
times and `OZMA_BENCH_INTERVAL_MS=150` for paced input. The default `auto`
tries EGL, drops it on reported failure and repaints through the CPU path.

| 150 ms after each submission | Focus p50 / p95 ms | Page p50 / p95 ms | Changes |
|---|---:|---:|---:|
| CPU | 37.62 / 75.44 | 60.26 / 77.96 | 38 |
| EGL | 5.17 / 6.92 | 13.91 / 18.14 | 48 |

Unpaced EGL took 45.07 ms median / 57.30 ms p95 over 100 changes. An earlier
run showed stalls in upload and draw despite a median swap under 0.2 ms.
These measurements end at API return and exclude panel scan-out. Do not infer
60 FPS or visible latency. The remote fixture exited successfully on SIGTERM;
no physical key events were generated. No trial files remain on the TV.

## Reference paths

On 27 December 2026 the 65U7SAU ran the ARMv7 binary from a temporary
directory under `/APPS` with the stock SystemUI still running. A shell launch
required `LD_LIBRARY_PATH=/basic/lib/directfb:/basic/lib:/vendor/lib/utopia:/vendor/lib`.
The manifest leaves library paths to the supervisor. The trial used the SSH
account, not the production `ui` identity. No persistent installation.

`OZMA_DFB_STATS=1` prints lock, upload including unlock, and flip times in
microseconds. With 40 ms between changes, synchronized full, synchronized
partial and unsynchronized partial presentations measured 66.4, 68.1 and
69.3 ms p95 overall. Keep synchronized full uploads. In the final unpaced
100-change run, median lock/upload/flip was 0.30/6.23/28.41 ms; p95 was
0.45/8.94/43.68 ms. Flip dominates. Neither the loaded MStar GLES2 driver
nor this timing proves that hardware acceleration ran. Check vendor compositor
cadence and window stacking before changing upload or decoder paths.

* `src/framebuffer.rs` samples a complete 1280×720 canvas at physical pixel
  centres. After a successful full frame, `(x, y, width, height)` damage limits
  CPU conversion and positioned writes. The first frame and recovery after an
  error require a full upload. The fbdev `accel` field alone establishes no
  usable operation. Preserve the dedicated panel, viewport, mode checks and
  snapshot restoration; there is no page flip or vsync guarantee.
* `src/vidaa.rs` expands 720p to 1080p in software, locks and writes every
  visible row using the returned pitch, unlocks and flips with sync. The next
  write lock may return an older buffer. Keep full uploads until preservation
  or buffer age is established across flips. DirectFB use alone does not
  demonstrate accelerated scaling or composition.
* Qualify decoding separately. The native KVMA path documents software H.264
  and scene overlays; the portable FFmpeg path does not select hardware
  acceleration. Measure decode, transfer, conversion and presentation costs
  independently before choosing a target for optimization.

## Evidence required before enabling a candidate

1. Run the backend tests separately with `cargo test --offline --locked
   --no-default-features --features framebuffer framebuffer::tests` and the
   equivalent `vidaa` command. Compare incremental and full output, including
   odd dimensions, clipping, four rotations, colour order, padding and panning.
   Verify the target build and package ABI against VIDAA.md. An emulated
   preview bypasses the window.
2. In a separately authorized hardware session, record model, firmware, build,
   driver/library versions, mode, pitch and supported operations. Require a
   matching documented ABI, capability checks and evidence that the selected
   operation runs on hardware. Do not guess DirectFB slots. Retain slave
   session 0, layer 1, existing permissions and non-exclusive input.
3. Compare the reference and candidate on identical static, focus, page and
   30/60 Hz workloads. Alternate disjoint damage across many flips, including
   removal of overlays, full redraws and first presentation. Check for stale
   pixels, seams, incorrect colour, tearing and lost input. Exercise idle wake,
   disconnect, focus loss, termination and cleanup. Test mode changes only on
   a controlled fixture. Verify safe fallback on unsupported formats or failed
   initialization; abandon invalid surfaces before resuming full presentation.
4. Record CPU time, bytes transferred, lock/upload/flip durations, dropped or
   coalesced updates, missed deadlines and p50/p95/p99 latency. Report measured
   panel response separately from software timings. Use the responsiveness
   plan's p95 targets: under 16 ms for feedback, 33 ms for local page changes
   and 50 ms for loopback receipt. Enable only for tested configurations with
   reproducible gains, correct output and no lifecycle or latency regressions.
