# Live H.264 loopback test

Run from `ozma-video/interop/peers` with Python 3.12 and the Rust dependencies
already cached. Only Python package installation needs a package index or
wheel cache. Use the tested versions below: an initial run with aioice 0.15.1,
pyOpenSSL 26.5.1 and cryptography 51.0.1 stalled during DTLS after ICE completed.

```sh
python3 -m venv /tmp/opencode/ov-peer
/tmp/opencode/ov-peer/bin/pip install aiortc==1.14.0 av==16.1.0 aiohttp==3.13.3 aioice==0.10.2 pyOpenSSL==25.3.0 cryptography==46.0.5 pylibsrtp==1.2.0
cargo build --manifest-path ../Cargo.toml --offline --locked --target-dir /tmp/opencode/ovnative
/tmp/opencode/ov-peer/bin/python live.py /tmp/opencode/ovnative/debug/ov-interop
```

Four aiortc peers in one process form two independent UDP WebRTC sessions.
The publisher encodes four moving luma bars as H.264 at 320×192, 30 fps.
The WHIP receiver decodes them. The WHEP sender re-encodes those same frames
for the subscriber. The test checks the first 32 decoded counters on both
legs against two complete 0–15 cycles, increasing subscriber PTS, dimensions,
ICE completion, DTLS connection, selected SRTP profile and RTP packet counts.
It fails on assertion errors or a 20-second timeout. A local run negotiated
PT 99 and SRTP_AEAD_AES_256_GCM, with 34 packets received at ingest and 33
at playback. Counts can vary while the source is running.

The temporary HTTP server and gathered UDP candidates use only 127.0.0.1
and ephemeral ports. The fixture overrides aioice address discovery before
binding, disables ICE servers and checks both SDPs. It uses aiortc's private
DTLS connection to read the negotiated profile. No camera or accounts.

This exercises a limited WHIP/WHEP flow (full SDP POST, 201 with Location,
DELETE and closure). The existing `ov-interop` binary runs Ozma's SDP selector
on each live offer and its result must match the answer. All media, HTTP
handling and WebRTC transport here use Python libraries. This does not test
the Ozma native helper, node routes, SFU forwarding, browser compatibility,
trickle, authentication, NAT/TURN, audio or resilience under packet loss.
