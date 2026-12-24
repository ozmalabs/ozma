# HLS delivery parity

Run from the standalone `ozma-media-parity` crate on Unix with the controller
Python environment, FFmpeg (lavfi, libx264, AAC), ffprobe and cached Cargo dependencies:

```sh
PATH=/applications/data/projects/ozmadev/ozma/.venv/bin:$PATH CARGO_BUILD_JOBS=2 cargo test --locked --offline --test hls_delivery
```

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
segment read and denies a fresh master request. Network delivery, independent
process discovery and Rust authentication of HLS requests remain open.
