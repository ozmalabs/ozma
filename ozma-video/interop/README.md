# OV54–55 local interoperability fixtures

From this directory run `python3 test_interop.py`. Select `Packaging` or
`Signaling` as a positional argument to run one suite. Requires Python 3,
FFmpeg with lavfi, libx264, HLS and DASH, and (for signaling) Cargo with
the Ozma RTP dependencies already cached. Cargo builds offline in a nested
workspace. Generated media is temporary. Only the signaling test listens,
on an ephemeral IPv4 loopback port. No camera, account or external service.

## Results on FFmpeg 6.1.1-3ubuntu5

Both tests passed locally. These results cover the following boundaries:

* **WHIP/WHEP**: localhost HTTP offer/201 answer, relative Location,
  opposite video directions, ETag/If-Match trickle PATCH and DELETE. Checks
  rejection of wrong MIME, direction, codec, packetization mode, stale tag,
  invalid fragment and repeated deletion. Compiles the actual
  `ozma-webrtc/src/sdp.rs` helper to select H.264 from mixed VP8/AVC offers.
  For payload types 107 and 119 the `ozma-rtp` packetizer fragments a real
  FFmpeg IDR into RTP including FU-A; depacketization preserves timestamp,
  marker completion and decoded pixels.
* **HLS/DASH**: one 320×180 baseline AVC source, 75 frames at 25 fps.
  Separate fMP4 HLS and DASH remuxes produced three one-second segments
  each. FFmpeg decoded both manifests to the same raw pixels as the source.
* **Low latency**: paced `-streaming 1 -ldash 1` produced a dynamic MPD
  during encoding and 25 moofs per segment. Final MPD and experimental
  `-lhls` media playlist decoded identically. No PREFETCH or PART tags
  observed in sampled playlists. The fixture separately writes a static
  HLS PART playlist using real fragment offsets. All 15 growing 200 ms
  part prefixes decoded to the expected frames starting at each IDR.
  Full-segment fallback also decoded. Builds without LDASH/streaming print
  a baseline-only result; experimental LHLS is conditional on muxer help.

## Integration still required

`ozma-webrtc/src/server.rs` serves Unix signaling and shared sample tracks;
the existing camera WHIP route is a separate ingest surface. This HTTP
fixture is a narrow synthetic peer with inert ICE/DTLS fields and a fixed
candidate check. RTP runs in memory. Connect real session ownership, ICE
and candidate application, DTLS-SRTP, RTCP, authentication and teardown
to the runtime and test with independent publishers and players. No browser,
TURN, audio, congestion or wire-level WebRTC claim follows from this test.

`ozma-node/src/hls.rs` already constructs FFmpeg fMP4 HLS commands. These
standalone muxer tests bypass the node, controller and runtime. DASH serving,
live partial publication, blocking reloads, preload hints, range requests,
chunked HTTP delivery, clock synchronization, player compatibility and
measured glass-to-glass latency remain unverified. The generated PART tags
are fixture-authored; FFmpeg playback alone may ignore them.
