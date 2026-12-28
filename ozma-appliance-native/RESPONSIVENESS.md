# Receiver responsiveness plan

Keep navigation and visual feedback local. The controller retains authority
over application state. A press means local receipt, never remote success.

1. Replace fixed sleeps with input and channel wakeups. Avoid sleeping on
   buffered events, preserve bounded backpressure and wake for animation deadlines.
2. Draw focus, presses and locally declared page changes without a round trip.
   Reset transient state on definition replacement or disconnect.
3. Reuse rasterised glyphs and unchanged pixels. Compare incremental renders
   against fresh full renders and check partial uploads across rotations.
4. Measure input handling and presentation independently of the controller.
   Target p95 below 16 ms for focus and feedback, 33 ms for local page changes,
   50 ms for loopback action receipt. Report p99, missed frame budgets and
   coalescing separately. Test 30/60 Hz updates without a physical device.
5. Run Xvfb, synthetic framebuffer, media and KVMA regressions. Rebuild both
   ARM targets and run emulated previews. Hardware acceleration, decoder speed,
   panel latency and physical remote verification require separate qualification.

## Optional native appearance

The native display reads `definition.meta.ozma_ir.appearance` once per model
rebuild. Each key is optional. Unknown names, invalid types and missing values
leave that setting at its original default.

| Key | Values | Native effect |
|---|---|---|
| `palette` | `warm`, `cool` | Dark background, panel, track and accent colours |
| `material` | `matte`, `luminous` | Darker or brighter solid panel within the palette |
| `typography` | `technical`, `editorial` | 1.5 or 0.5 px tracking in the bundled font |
| `density` | `compact`, `comfortable` | 3 or 8 px card inset; short rows retain 1 px |
| `shape` | `square`, `rounded` | 0 or 16 px panel radius, clamped to fit |

Explicit theme and widget styles apply after these defaults. The light theme
resets colours and tracking. The presets leave hit areas, accessible labels,
focus thickness and motion unchanged. They load no assets and schedule no new
frames. Changes to panel geometry invalidate the full composition. Focus-only
updates use the current inset and radius to repaint the affected strips.

## Execution · 27 December 2026

`cargo build --release --locked`, then from this directory run
`xvfb-run -a -s '-screen 0 1280x720x24' ../.venv/bin/python check_latency.py`
with the dependencies in the README. The test uses XTest and a loopback peer.
Release results in milliseconds (p50 / p95 / p99):

| Measurement | p50 | p95 | p99 |
|---|---:|---:|---:|
| XTest to focus presentation report | 1.39 | 1.83 | 2.28 |
| XTest to local page presentation report | 1.57 | 2.27 | 3.07 |
| XTest to loopback action receipt | 0.13 | 0.16 | 0.21 |
| Hisense focus including Flip | 40.92 | 58.24 | 60.02 |
| Hisense local page including Flip | 42.71 | 60.55 | 72.22 |

The virtual display presented 30/30 and 60/60 scheduled changes over one second
each. `OZMA_UI_STATS=1` emits timing JSON on stderr per submitted frame and a
summary on normal shutdown. Percentiles cover the latest 4096 samples; counts
cover the whole run. `input_us` starts at the evdev timestamp on VIDAA when
the monotonic clock is available, otherwise after the backend reports a key. The
XTest numbers include injection and reporting overhead. `over_60hz_budget`
counts work taking over 16.666 ms. `coalesced_updates` counts extra changed
snapshots consumed in a single pass. Neither measures physical dropped frames.

Input wakes the socket worker and display updates wake the UI. Focus and page
changes are local. A submitted press stays highlighted for at least 120 ms
unless superseded. `--display` requests `action_receipts`; the server echoes
the decimal idempotency key after dispatch. An unrelated receipt cannot clear
the highlight. Without a matching receipt it expires at 750 ms. `--connect`
uses the short flash. A receipt does not imply successful execution.

For `--display` and `--connect`, `definition.meta.ozma_ir.interaction.mode`
can opt into `fluid` feedback. The focused border starts tinted toward the
foreground and returns to its accent over `durations.focus` (160 ms),
`reveal` on local page changes (200 ms), or `settle` after release (220 ms).
`press` replaces the 120 ms minimum above. These are integer milliseconds,
all four required in 0–300 ms with a 40 ms minimum for press visibility. Invalid
sets retain static feedback, matching the browser's motion veto. Zero disables
an individual fade. The 750 ms receipt timeout is unchanged. New input
interrupts the fade immediately. Only a running fade schedules extra frames,
at roughly 16 ms intervals, skipping missed frames. No page contents move.
`still`, absent or unknown modes, and `OZMA_REDUCED_MOTION=1` at startup
keep the original static ring and press feedback.

The TV trial used `--bench-ui examples/pages.json` with a watchdog, 50 model
focus changes and 50 page changes. `--bench-render` skips the window. No
remote injection was used. These are synthetic software timings through Flip,
not physical key-to-photon measurements. See [driver results](ACCELERATION.md).
## Rich Home · Hisense Q0618 · 29 December 2026

`--bench-home` opens a window without network or preference writes. It
submits one seed, 12 focus and 12 page changes with 125 ms pauses, then
schedules 120 highlight changes over two seconds. It skips elapsed ticks;
`missed` counts skipped ticks plus submissions finishing after their own
deadline. `submitted` counts API returns, not physical frames. The navigation
workload measures model key handling through presentation on a fixed snapshot;
real Home also reads and rebuilds live fields. The GPU-only phase measures a
stable Home card. No UI text or base layer changes during the pulse.

The committed rich Home candidate (23cf405dc) submitted 85 frames in 2.021 s
with 0 bytes of texture upload in the animated phase. Focus/page p95 was
18.71/28.12 ms, animation p95 33.58 ms. The 60 Hz target failed. A reset to
the resting border and changes to live data use the regular retained texture
path. Other pages and paired layouts use the same feedback scheduler with
software rasterisation. `OZMA_GPU_RING=0` disables the shader. The optional
`OZMA_EGL_BUFFER_AGE=1` path needs EGL_EXT_buffer_age (absent in this trial).
Use `EGL_PLATFORM=surfaceless cargo test --locked --no-default-features
--features vidaa,network offscreen_pq -- --ignored` for pixel comparison.
