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
  entries including ready jobs. Failed jobs can be retried. The queue retains
  ready packages even after clients drop their job handles. The last owner of
  the disposable fixture releases the source, database and remaining packages.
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

## Reservation and restart boundaries

Admission inserts a row in a private `reservations.sqlite` before starting a
worker. The row pins the synthetic grant ID, offer revision, source SHA-256
and byte budget. Its integer ID determines the staging and published directory
names. The database contains no paths. Ordinary failure and cancellation remove
the output and release the reservation.

After decode verification the worker hashes and syncs the four files and their
directories. It updates the reservation with the package digest inside a SQLite
transaction, renames the directory, syncs the parent and commits before reporting
`Ready`. A crash between rename and commit leaves an uncommitted directory;
recovery discards it even if its playlist looks valid.

`queue.interrupt().await` consumes the queue, invalidates its handles and stops
workers while deliberately retaining pending reservations and staging files.
The returned single-use `Restart` owns the original synthetic source and limits.
`restart.reopen(&current_grants).await` opens a fresh database connection and
rebuilds the queue from disk. Supply the complete set of current grants. Omitted,
revoked and superseded grants lose their packages. `grant.advance_revision()`
models an offer change while offline. Recovery rechecks source identity, private
file modes, layout, budget and the digest of the previously decoded package.
`queue.published(&grant)` retrieves a surviving result without starting an
encoder. Recovery never accepts a caller-selected directory.

Tests interrupt a queued job and real FFmpeg verification, check preservation
of a committed segment by inode, simulate rename before commit, and invalidate
a segment without changing its length. They also revoke and supersede grants
while offline. This exercises a queue restart within the disposable fixture;
the fixture owner and synthetic grant authority stay in process. There is no
production controller registration, process-crash discovery, GPU path, track
selection or multi-variant ladder. Revocation cannot recall an exported path.

From `ozma-media-parity`, with the controller environment, FFmpeg, ffprobe and
cached Cargo dependencies:

```sh
export PATH=/applications/data/projects/ozmadev/ozma/.venv/bin:$PATH CARGO_BUILD_JOBS=2
cargo test --locked --offline --test hls_jobs --test hls_delivery
cargo clippy --locked --offline --test hls_jobs --test hls_delivery -- -D warnings
```
