# Offline HLS preparation jobs

`ozma-media-parity/src/hls_jobs.rs` provides a Unix Tokio queue scoped to one
private synthetic source and one CPU profile. `Queue::synthetic(workers,
capacity, max_bytes)` creates four seconds of 1280×720 test video and sine
audio. There is no source path, destination path, URL or encoder argument.

`Grant::issue()` represents a single synthetic authorization for that source.
Use `queue.submit(&grant)` inside Tokio, `job.subscribe()` for state snapshots,
`job.cancel()` to cancel shared work and `job.wait().await` for the published
directory. Keep the handle alive through playback. Copies of one grant share
pending, encoding, verifying and ready work; separate issuances never share
packages. Revocation is terminal. The queue checks it at admission, worker
start, publication and result retrieval. The grant lock covers the final check
and same-filesystem rename. Cancellation and publication serialize through the
job state; cancellation cannot retract a completed rename.

Limits per queue:

- 1–4 workers, at most 128 pending plus running jobs, and at most 128 retained
  entries including ready jobs. Failed jobs can be retried. The queue holds
  weak references; dropping the last completed job releases its package.
- 30 seconds for source generation, 60 seconds each for encoding and decode
  verification. Cancellation or timeout kills and reaps the active child.
- Up to 16 MiB per package. The worker samples staging usage every 50 ms and
  checks again after encoding. This allows transient overshoot. The private
  staging directory is removed on failure before waiters see the terminal state.

The fixed profile follows `controller.media_hls.package_hls_vod`: libx264
veryfast at 2.8 Mbps, stereo AAC at 128 kbps, two independent two-second MPEG-TS
segments. Rust checks playlist references, duration, file layout, source hash
and full master playback before publication. The integration test invokes the
Python recipe separately on the same source. It requires identical playlists
and decoded audio SHA-256 values for the master, variant and each segment.
Independent lossy encodes can yield different pixels. The test requires 96
paired frames per playlist and 48 per segment, each with at least 30 dB PSNR
against the reference. The [delivery checks](hls-delivery.md) separately exercise
the Python HTTP handler with a temporary MediaIndex.

The queue uses process-local synthetic grants. It has no production controller
registration, durable reservation, restart recovery, GPU path, track selection,
or multi-variant ladder. Published paths are local fixture data; revocation
cannot recall a path already handed out.

From `ozma-media-parity`, with the controller environment, FFmpeg, ffprobe and
cached Cargo dependencies:

```sh
export PATH=/applications/data/projects/ozmadev/ozma/.venv/bin:$PATH CARGO_BUILD_JOBS=2
cargo test --locked --offline --test hls_jobs --test hls_delivery
cargo clippy --locked --offline --test hls_jobs --test hls_delivery -- -D warnings
```
