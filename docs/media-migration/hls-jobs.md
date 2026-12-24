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

In-process tests interrupt a queued job and real FFmpeg verification, remove
abandoned staging trees, and invalidate a segment without changing its length.

## Publisher process crashes on Linux

The two `sigkill_` tests keep the disposable fixture and grant authority in the
parent. The parent reserves a job, then launches the same test executable with
the fixed `publication_crash_worker` test selected. Cargo lists this helper as
ignored in the outer run; the parent explicitly runs it in each child. The
child requires an inherited Unix socket, checks the peer executable through
`/proc` and checks the private working directory name against the peer PID.
The socket request contains only the reservation number and source digest.
The child reads the pinned binding from SQLite and runs the same preparation,
FFmpeg verification, file sync and publication code as an ordinary job.

The child blocks at each checkpoint. The parent either kills it after rename
and directory sync with the SQLite transaction open, or authorizes commit and
kills it immediately after commit returns, before the job can report `Ready`.
The parent waits for the child and requires `SIGKILL` as the termination signal.
No elapsed-time estimate selects the crash point.

The first case checks that the renamed master and rollback journal exist before
recovery and that reopening releases the reservation and removes the package.
The same source and grant can be retried. The second case checks the recovered
segment inode and bytes, source inode, and reuse without encoding. Separate
post-commit kills exercise grant revocation and revision changes before reopen.
The recovered delivery test also checks revocation during a segment read.

## Complete queue owner loss on Linux

The `owner_loss_` tests put the entire queue in a separate process. A supervisor
creates a private disposable directory and issues a synthetic binding over an
inherited Unix socket. The owner generates the source, initializes SQLite,
publishes one job and reports the source digest. It starts a second job and
signals the supervisor once the staging files have been verified and synced,
before the rename. FFmpeg has exited at that point. The supervisor sends
`SIGKILL`, reaps the owner and checks the termination signal.

Each discovery starts a fresh copy of the test executable. The fixed
`queue_owner_worker` entry point is ignored by the outer runner and explicitly
selected in the child. It uses the same peer and directory checks as the
publisher test. The supervisor retains the directory, binding ID and source
digest. It passes a fresh authorization decision and expiry, plus the expected
source digest. No paths, package IDs, queue objects or `Restart` handles cross
the socket. The discovery process reconstructs the fixed profile, checks the
source and scans the SQLite reservations using the shared reconciliation code.
The database alone cannot authorize a viewer.

The tests check that a changed source stops recovery before any cleanup. Once
the original source is restored, the abandoned reservation and staging tree disappear,
two independent discoveries read the original segment inode without re-encoding,
and a same-size segment mutation invalidates the package. Missing or expired
authorization removes the package; later reauthorization cannot resurrect it.
Each supervisor holds one of the existing two fixture permits throughout its
children's lifetimes. The supervisor removes the directory at the end.

This covers loss of the queue process while the external fixture supervisor
survives. It does not simulate power loss, a compromised database and matching
media rewrite, or loss of the external authorization service. There is no
production registration, GPU path, track selection or multi-variant ladder.
Revocation cannot recall an exported path.

From `ozma-media-parity`, with the controller environment, FFmpeg, ffprobe and
cached Cargo dependencies:

```sh
export PATH=/applications/data/projects/ozmadev/ozma/.venv/bin:$PATH CARGO_BUILD_JOBS=2
cargo test --locked --offline --test hls_jobs --test hls_delivery -- --test-threads=2
cargo clippy --locked --offline --test hls_jobs --test hls_delivery -- -D warnings
```
