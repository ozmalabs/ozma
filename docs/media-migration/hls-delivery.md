# HLS delivery parity

Run from the standalone `ozma-media-parity` crate on Unix with the controller
Python environment, FFmpeg (lavfi, libx264, AAC), ffprobe and cached Cargo dependencies:

```sh
PATH=/applications/data/projects/ozmadev/ozma/.venv/bin:$PATH CARGO_BUILD_JOBS=2 cargo test --locked --offline --test hls_delivery
PATH=/applications/data/projects/ozmadev/ozma/.venv/bin:$PATH CARGO_BUILD_JOBS=2 cargo clippy --locked --offline --test hls_delivery -- -D warnings
```

## Python handler comparison

`tests/hls_delivery.rs` starts `scripts/hls_delivery_fixture.py` with only PATH
inherited and Python isolated mode enabled. The script accepts no arguments.
It creates a private temporary directory, renders four seconds of synthetic
720p video and tone, and binds the source hash to a synthetic ready offer.
It reserves a MediaIndex session, runs `package_hls_vod` with one CPU variant
and two-second segments, and publishes the package in the temporary index.

The Python oracle issues authenticated requests to the production
`GET /api/v1/media/hls/{session_id}/{asset_path}` handler via FastAPI TestClient.
Each phase pauses for a fixed acknowledgement while Rust opens the same index
read-only and reads the package independently. The child supplies its own
temporary root; callers cannot select a database, source, request or output path.
The test checks cleanup after the child exits. No listener, provider or live
controller is involved.

The comparison covers status, content type, content length, Cache-Control,
X-Content-Type-Options, error detail and SHA-256 of the full response body.
The success phase covers the master, variant playlist and every generated TS
segment. Rust also checks playlist signatures and MPEG-TS packet sync bytes.
The refusal cases cover an unlisted file, encoded traversal, a variant symlink
outside the package, a file symlink, permissive mode, empty file and missing file.
Clock overrides test the exact grant and session expiry boundaries. The final
phase returns to the valid time window, revokes the original grant and adds a
replacement for the same offer. All original assets must remain unavailable.

This is a test-only projection for a fixed viewer, canonical UTC timestamps,
an offer without placement dependencies and a bounded package.
Rust checks the pinned grant and catalog state again for each 64 KiB segment
block. In a separate interruption check, Python confirms the largest segment
is readable, then waits for Rust to read its first block. Python commits the
revocation and replacement before allowing Rust to continue. The next check
rejects the grant, so Rust discards the buffered result without reading a
second block. This does not measure bytes already sent over a network.

Four additional interruptions after the first block replace the segment with
an identical copy, substitute a symlink for its variant directory, broaden the
file mode or add a hard link. Rust uses `openat` with `O_NOFOLLOW` for each
component under the trusted fixture root and checks the opened file and current
path before and after reads. Each interruption discards the response after one
block. This checks specific interleavings; it cannot rule out changes between
checks.

`recovered_rust_package_obeys_delivery_revocation` runs [Rust packaging](hls-jobs.md),
interrupts the queue, reopens its reservations and feeds the recovered package
through the same reader. Both playlists and both segments match the published
bytes. Revoking the synthetic grant after the first 64 KiB interrupts the next
segment read and denies a fresh master request.

## Authenticated loopback delivery

`loopback::recovered_hls_over_authenticated_host` publishes a synthetic Rust
package, interrupts and reopens the queue, and obtains the package through
`Queue::published`. The test signs a temporary ABI 1.6 manifest containing the
media manifest's HLS GET route. An isolated capability Host admits and activates
the in-process worker. Axum serves the capability Edge on `127.0.0.1` with an
OS-assigned port. The controller's `CoreAuthenticator` uses temporary users,
JWT keys and a revocation list in the private fixture. Nothing is registered
with a running controller.

A TCP client sends HTTP/1.1 requests with a forged viewer header. Missing,
invalid and revoked bearer tokens receive 401. A JWT without read scope receives
403. The test checks that none reach the worker. A second authenticated reader
reaches the worker but receives 403 because the verified principal differs from
the fixture's bound viewer. The worker receives no Authorization header. An
unknown session, unlisted asset and missing segment receive 404.

For the bound viewer, both playlists and both segments must match the recovered
files byte for byte. Responses must carry the correct MIME type, Content-Length,
`Cache-Control: private, no-store` and `X-Content-Type-Options: nosniff`.
Worker-generated denials also require the private cache policy.

The same checked reader buffers playlists and sends segment blocks through a
one-slot channel to the Host. A test-only gate holds the reader after one 64 KiB
block. Once the client confirms those bytes, the test revokes the playback grant
and releases the gate. The client must observe EOF or reset before another byte,
short of the declared length. New master, variant and segment requests then
receive 404. JWT revocation is tested at request admission; the mid-response
check concerns the queue grant. The gate establishes a specific interleaving
and does not measure how much a freely running connection could buffer.
