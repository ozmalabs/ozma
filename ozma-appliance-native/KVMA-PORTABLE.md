# Portable KVMA viewer

Set `OZMA_PORTABLE_KVMA=1` for `package.sh`, or enable `portable-kvma`
with Cargo. Keep desktop `kvma` disabled for this build. Select a Window
backend separately, for example `--no-default-features --features framebuffer,portable-kvma`.

```text
--kvma --offer FILE --cert FILE [--control]
```

Use a private JSON `SessionOffer` (contains a bearer token) and an independently
trusted self-signed node certificate in binary DER, each at most 1 MiB. The
first direct QUIC IP:port descriptor (optional `quic://` prefix) must include
the matching SHA-256 fingerprint. The transport uses that DER as its only trust
anchor and verifies the node's default `localhost` TLS name. No certificate
discovery, DNS, relay, candidate traversal or WebTransport fallback is provided.

The node must have accepted the session and granted View. Pending consent,
denial, loss of readiness or a missing requested grant ends the viewer. A
retained request in an approved session is historical. `--control` additionally
requires Control and allows arrow/OK key taps only within three seconds of a
presented frame. Back and Quit exit locally, including during connection.
Touch is ignored. Viewer mode sends no input, including ReleaseAll.

Install `ffmpeg` on PATH with the H.264 Annex B decoder, scale/pad filters,
BGRA rawvideo and pipe support. The first compatible video channel is used;
an unspecified format is assumed H.264. The decoder starts at a keyframe,
letterboxes to 1280×720, and may buffer until the next access unit. If two
queued frames accumulate behind the current write, further overflow drops
queued frames and waits for a keyframe. There is no audio, pointer forwarding,
scene composition, hardware acceleration selection or automatic reconnect.

The Rust build uses the QUIC-only transport feature and the existing hybrid
TLS implementation (AWS-LC and ring still need a target C toolchain). It does
not build the desktop decoder, playback stack or FFmpeg. Runtime FFmpeg has
its own distribution-specific dependencies.

## Synthetic checks

`pinned_loopback_viewer` creates an ephemeral loopback QUIC server and checks
the handshake, pin failures and permission gates. Run `synthetic_h264` with
`-- --ignored` on a host with FFmpeg lavfi and libx264 to exercise decoding
without a display or input device. `cargo test --features portable-kvma --test
kvma_loopback` launches the real CLI under Xvfb and checks decoded pixels and
exit on Bye. ARMv7 preview was checked in QEMU. Target playback speed and
interoperability with a live node remain unverified.
