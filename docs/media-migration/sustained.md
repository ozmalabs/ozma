# Sustained synthetic local media qualification

## Scope

`scripts/qualify_media_sustained.py` is a repeatable, configurable synthetic
sustained-playback run against the real packaged Python media service
(`scripts/ozma_media_service.py`) and the release `ozma-media-native` CLI with
real headless `mpv`.

Each run creates a private disposable directory and loopback-only service with
the opt-in shared SQLite playback store enabled
(`setup --shared-playback`), generates one long synthetic H.264/AAC clip, and
drives:

1. a sustained **direct** playback session for at least 125 seconds (default
   130), well past two 60-second playback lease TTLs, with automatic 20-second
   client heartbeats;
2. pause, seek, resume and stop on that direct session, with controller
   progress and private local progress checks;
3. a fresh native client resuming from controller-persisted progress;
4. an **HLS** playback session through the controller's HLS packager and
   loopback proxy (default 45 seconds, two heartbeats), including pause, seek,
   resume, package inspection, stop and HLS session/package cleanup;
5. a final fresh-client resume after the HLS stop;
6. read-only FFmpeg/mpv/GPU/physical-output inventory, plus an optional explicit
   one-second synthetic `h264_nvenc` encode inside the temporary root.

The script prints a JSON report and exits `0` only when every check, including
cleanup, passes. Credentials and lease secrets are kept out of argv, output,
state files and the report.

**This is not Rust cutover sign-off.** It qualifies same-host disposable Python
service playback with synthetic media and null `mpv` outputs only. It does not
qualify Rust media/ownership, live providers, physical displays/audio, network
delivery, A/V sync, real content profiles, or sustained load capacity.

## Reproduction

From the repository worktree, with the project virtual environment first on
`PATH`:

```sh
PATH=/applications/data/projects/ozma/.venv/bin:$PATH \
  ../ozma/.venv/bin/python scripts/qualify_media_sustained.py \
  --tmp-parent /tmp/opencode \
  --probe-gpu-encode --gpu-index 0
```

Useful options:

- `--direct-seconds` (125–600, default 130; values below 125 are rejected);
- `--hls-seconds` (25–600, default 45; values of 125 or more apply the
  two-TTL heartbeat assertion to HLS as well);
- `--clip-seconds` (default `max(180, direct + 30, hls + 30, seek + 30)`);
- `--width`, `--height`, `--fps`, `--seek-seconds`;
- `--probe-gpu-encode` with `--gpu-index` for the explicit temporary
  `h264_nvenc` probe;
- `--hls-encoder libx264|h264_nvenc` (default explicit CPU fallback
  `libx264`);
- `--hls-start-trials` (1–10, default 1): additional fresh-client HLS
  start/stop/package-cleanup trials before the sustained HLS session;
- `--max-wall-seconds`, `--mpv`, `--native-bin`.

The disposable root must be created outside live/production locations and the
repository; the final temporary root is validated mode `0700`. The script
strips ambient `OZMA_*`, proxy, display, Wayland, PulseAudio and runtime env
vars from children, uses a fresh loopback port (never 7380), does not configure
Jellyfin/Kodi/provider settings, and runs `mpv --vo=null --ao=null
--force-window=no` via the native `--headless` mode.

Focused tests:

```sh
../ozma/.venv/bin/python -m pytest -q tests/unit/test_media_sustained.py
```

They cover option bounds, private-directory guards, secret redaction, native
line parsing, sustained/short heartbeat invariants, service environment
isolation (shared playback required, provider keys refused), child env
sanitization, inventory/GPU-probe command safety (including mocked
`nvidia-smi` discovery on CPU-only hosts), native process cleanup, shared
playback SQLite inspection, repeated HLS start option validation, and fast CLI
validation/help behavior.

## Final local run

Executed on 2026-12-24 against this worktree using the command above with the
project virtual environment first on `PATH`. The script's JSON report was kept
at `/tmp/opencode/sustained-report5.json` (temporary evidence, outside the
repository).

| Item | Observed result |
|---|---|
| Shell wall time (`/usr/bin/time`) | **206.72 s** (report total 206.2 s; 206.62 s including cleanup) |
| Result | **PASS** — all checks true |
| Direct sustained playing wall time | **130.011 s** (requirement ≥125 s) |
| Direct heartbeats | **6** observed, first at 20.238 s lease elapsed, last at 120.392 s; lease active past 60 s and 120 s |
| Direct transport | paused at 130042 ms and held stable; seek landed at 15000 ms; resumed 15042 → 16542 ms; stop closed lease and saved progress 16542/180021 ms |
| Direct progress checks during sustain | at ~60.1 s: saved 55833 ms vs client 60125 ms; at ~120.2 s: saved 117250 ms vs client 120208 ms |
| Direct stop/resume | fresh client reported `resume: position_ms=16542 source=controller`, advanced and stopped at 18000 ms; local progress matched |
| HLS playing wall time | **45.027 s**, **2** heartbeats |
| HLS package | 93 private files, 32,302,813 bytes, 2 variants; master playlist HTTP 200; after stop HTTP 404 and package directory removed |
| HLS transport | paused at 45063 ms and held stable; seek landed at 15000 ms; resumed 15063 → 16563 ms; stop saved progress 16563/180011 ms |
| Post-HLS resume | fresh client resumed 16563 ms from controller and stopped at 18000 ms |
| Total playback wall time | **178.249 s** (direct + HLS + both short resumes) |
| Shared playback SQLite | enabled; private DB; integrity `ok`; 4 session rows verified (`direct`, `direct_resume`, `hls`, `post_hls_resume`), all `state=closed`, `active=0`, not invalidated |
| Synthetic clip | 180.0 s, 640×360 @ 24 fps H.264/AAC, 38,551,591 bytes, SHA-256 `68f502b8e01239801464451d60a5a449add26b2649ea1db8e8a552be04fa6b0d`; unchanged after playback |
| Packaged service | `scripts/ozma_media_service.py` setup → validate → preflight (upstream skipped) → scan 1 item/1 offer → single Python owner start → authenticated health → stop; loopback port closed after stop |
| Native/mpv | release native binary SHA-256 `73259bc0b298157b03ba40232f9f89b5b823eed10e362f576955400a090d9279`; mpv 0.37.0; `/proc` cmdline confirmed null audio/video and no window for every session; all clients exited 0 |
| Local state/secrets | private 0700 dirs / 0600 files; 2 state files per client; no bearer token, lease token field or password in argv, output, state or report |
| Cleanup | service stopped without force kill, all native/mpv processes gone, no remaining PIDs referencing the temp root, temporary root removed |

The live shared registry lazily sweeps `expired=1` onto already-closed rows
after their original expiry passes while the service remains running. The two
direct rows showed that sweep flag after the later HLS/resume work; they
remained `state=closed`, `active=0`, and not invalidated, matching the immediate
API closed observations and final progress checks.

### Read-only host capability inventory

Observed during the final run:

| Capability | Read-only observation |
|---|---|
| FFmpeg / ffprobe | 6.1.1-3ubuntu5; decoders include `h264`; encoders include `libx264` and `h264_nvenc`; hwaccels `cuda`, `drm`, `opencl`, `qsv`, `vaapi`, `vdpau`, `vulkan` |
| mpv | 0.37.0 with FFmpeg 6.1.1 library |
| GPU (`nvidia-smi --query-gpu`) | GPU 0: NVIDIA GeForce GTX 1660 SUPER, 6144 MiB total / 2953 MiB free, driver 610.57.04; GPU 1: NVIDIA GeForce RTX 3090, 24576 MiB total / 4665 MiB free |
| Optional explicit GPU probe | requested on GPU 0; `h264_nvenc` encoded 1.0 s of silent synthetic 160×90 H.264 (52,443 bytes), probed successfully, output removed; no host audio input |
| Physical outputs | 10 DRM connectors found (`/sys/class/drm`), **all disconnected**; no `DISPLAY`/`WAYLAND_DISPLAY`; not used |
| Host audio | 3 ALSA cards present in read-only `/proc/asound/cards`; host audio was not modified or used; `mpv` ran with `--ao=null` |
| GPU HLS | not exercised; HLS packaging used explicit CPU `libx264` |

All temporary GPU-probe and HLS files were confined to the private root and
removed with it.

## Transient HLS startup investigation (2026-12-24)

The two earlier failed development invocations before the final default run
were re-investigated without controller edits, GPU/device use or live
providers. The first failure was a wait for the native `playing` line that hit
the script's 180 s startup timeout; the second reported a native startup error
before the `playing` line about 17 s after HLS start. The pre-fix script did
not retain the matched error line from the second run, so its exact message is
unavailable.

Short repeated synthetic loopback HLS trials used the existing release binary
(SHA-256 `73259bc0b298157b03ba40232f9f89b5b823eed10e362f576955400a090d9279`),
the packaged service, a fresh native client/package per trial, 180 s clip and
`--hls-encoder libx264`. With normal host load, 12 trials passed (cold
packaging 12.3–14.3 s, mpv startup 0.5–1.3 s) and 40 trials using a 30 s clip
also passed. Under 32-way synthetic CPU contention (`stress --cpu 32`), the
old binary reproduced the startup failure in 4 of 9 trials:

```text
error: controller request failed: timed out waiting for HLS job
```

Each failure occurred at ~30.0 s after `play --hls`; the controller's async
HLS job continued and completed, and one package became ready about 41 s after
the native client had already abandoned the job. Cause: the native client's
default async HLS job deadline was 30 s (`DEFAULT_HLS_JOB_TIMEOUT` in
`ozma-media-native/src/api.rs`), shorter than legitimate cold HLS packaging
under contention.

Fix: raised the native default HLS job timeout to 120 s and added the Rust
regression test `default_hls_job_timeout_covers_slow_cold_packaging` in
`ozma-media-native/tests/hls_async.rs`. Rebuilt release binary SHA-256
`09b507a5b081db979b9ea5b9d09674d2eec4f4bf5724fb8ae81e23a7a9d52e7d`. Four
repeated contention trials with the rebuilt binary all passed, including a
60.6 s cold packaging trial that the old binary would have timed out.

`scripts/qualify_media_sustained.py` now also supports
`--hls-start-trials N` (1–10) to run extra fresh-client HLS
start/stop/package-cleanup trials before the sustained HLS session. Verified
with `--direct-seconds 125 --hls-seconds 25 --hls-start-trials 2`: PASS, total
wall time 193.1 s, repeated trial startup 12.863 s, 93-file package cleaned,
closed HLS HTTP 404, all session rows closed; temporary report at
`/tmp/opencode/sustained-repeated-start-report.json`.

The failure was a native startup wait bound, not controller/package corruption.
No controller files were changed. Severe contention can still legitimately
fail HLS packaging or exceed the remaining wait bounds; those failures are now
visible as sanitized native error lines rather than an unexplained wait.

## Resource bounds

- Wall budget: default `max(300, direct + hls + 240)` = 415 s; final run 206.72 s.
- Clip: 180 s synthetic 640×360, 38,551,591 bytes, below the 256 MiB bound.
- HLS package: 93 files / 32,302,813 bytes, below 5,000 files / 512 MiB bounds.
- Native output is line-bounded (4,000 lines); service/client/mpv subprocess
  calls have bounded timeouts; service health/start/stop and scan are bounded.
- One packaged service owner and one active playback client at a time; final
  cleanup verifies no remaining service, native or mpv processes and removes
  the temporary root.

## Gaps and non-claims

- Local single-host Python service and Python-only shared SQLite registry
  only. No Rust cutover, Rust parity, multi-process fencing handoff, network
  or multi-host coordination was qualified.
- No live provider or receiver configuration; Jellyfin/Kodi/provider env keys
  are refused or stripped. No live network calls were made.
- Headless null video/audio outputs only. No decoded frame capture, audio
  capture, A/V sync, host audio device routing or physical display/audio
  qualification. Physical outputs were unavailable (all DRM connectors
  disconnected) and intentionally untouched.
- Synthetic H.264/AAC SDR clip at 640×360 only. No real-content, HDR, subtitle,
  alternate-track, transcode-quality or long-duration capacity claim.
- The optional GPU encode probe is one bounded 1-second 160×90 `h264_nvenc`
  encode on GPU 0. It does not establish sustained GPU encode capacity, GPU HLS
  or GPU decode. `--hls-encoder h264_nvenc` exists as an explicit opt-in and was
  not exercised in the final run.
- Two earlier development invocations before the final run did not complete
  HLS startup (one timed out waiting for the playing line; one reported a
  native HLS startup error before the playing line). Their temporary state was
  cleaned. The final default run passed, and the script now fails fast on
  native error lines. Repeated contention trials later reproduced a concrete
  native failure (`timed out waiting for HLS job`) caused by the 30 s default
  HLS job timeout; that default is now 120 s and is covered by a native
  regression test and `--hls-start-trials`. See the transient HLS startup
  investigation section above.
- The shared SQLite registry is local-disk single-host coordination. Closed
  rows can later acquire the registry's lazy `expired=1` sweep flag while the
  service stays up; closure is asserted from the immediate API closed
  observation plus `state=closed`, `active=0` and non-invalidation in the
  stored row.
- `tests/unit/test_media_sustained.py` is fast unit/component coverage and does
  not repeat the ~207-second playback run inside pytest; the full run was
  executed manually and recorded above.
