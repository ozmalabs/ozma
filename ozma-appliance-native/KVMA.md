# Native KVMA mode

Build with `--features kvma` on a native desktop with the Ozma client build prerequisites. The optional dependency graph includes OpenH264, Opus, native transport and, on Linux, ALSA and Secret Service. Embedded cross-builds are unverified. The feature-disabled entry point returns a build instruction.

```text
ozma-appliance-native --kvma --offer FILE --cert FILE [--control [--pointer]] [--audio]
```

Supply a fresh JSON `SessionOffer` (regular file, at most 1 MiB, mode `0600` on Unix) from an independently authorized, prepared Ozma session and the trusted node certificate (DER or PEM). Treat the offer as a secret: it contains the session token and may include relay credentials. Keep it private and outside version control. Use a view-only offer for viewing. The client neither creates sessions nor approves consent. It uses `NativeSessionClient` for pinned QUIC, Hello/HelloAck, events, input and teardown. Connection timeout: 20 seconds.

* Default: silent viewing. The session must be ready, streaming or degraded and grant View. A new consent request, denial, loss of requested permissions, track stop or session end stops playback.
* `--control` also requires Control. Arrows and OK send paired USB HID key events (arrows and Enter). Add `--pointer` to use relative pointer steps and left clicks instead. The node backend must support relative motion. Input requires a frame presented within the last three seconds; static or stalled streams can temporarily disable it. Back and Quit always stay local.
* `--audio` also requires Audio. Linux plays Opus through the default ALSA output, assuming 20 ms packets. No microphone, camera or clipboard is opened.
* After input, shutdown uses the native client's best-effort ReleaseAll and Bye, which can end the session. Otherwise the client detaches without sending input. The node enforces the token and session grants independently.

Video uses the shared client-core assembler and software Annex-B H.264 decoder, selecting the first completed video track and fitting it into 1280×720 ARGB with black bars. The native scene compositor blends presented image overlays over each video frame. A `ScenePresented` event also redraws the latest base frame immediately, so an overlay can change or disappear between video frames. Use a single video track. There is no track switcher, A/V synchronization or automatic reconnect. Decode and output errors stop playback.

## Isolated tests

`cargo test --features kvma kvma::` exercises grants, local exit keys, keyboard and mouse event construction, out-of-order synthetic H.264 fragments into an in-memory framebuffer, and Opus silence into `NullAudioSink`.

For the Linux x86-64 desktop smoke test, install `Xvfb` and run from `ozma-appliance-native`:

```sh
CARGO_PROFILE_TEST_DEBUG=0 cargo test --features kvma --test kvma_loopback
```

The test starts its own Xvfb display with TCP disabled, a fake QUIC node on `127.0.0.1` with an ephemeral certificate, and the Cargo-built appliance CLI with a view-only offer. It verifies Hello, sends a synthetic 32×32 red H.264 frame, and reads the Xvfb framebuffer to check the visible red square and black side bars. The CLI must stay alive until the node sends Bye and then exit successfully. The test rejects unexpected viewer traffic and transport errors. It reports a missing QUIC close notification separately because the client runtime can stop before the final packet reaches the peer. No physical display, capture source, input device or audio output is required. The smoke test covers the base video path; it does not send scene resources or exercise live nodes or embedded backends.
