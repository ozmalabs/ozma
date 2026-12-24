# L-media-probe: provisional consumer check

`tools/media-probe-consumer` links `ozma-media-probe` by path in its own
Cargo workspace. **Only the test harness is linked.** Production linkage and
video-streams API review remain open under [L-media-probe](../controller-capability-migration-plan.md).
The [library checks](probe-qualification.md) cover M0 and FFmpeg inventory.

## One shared local file

Python creates a half-second Matroska file with 96×64 SDR H.264 at 10 fps,
mono English AAC, default French FLAC and forced SubRip. The Python consumers
and Rust `probe_local_file` read the same temporary file. The Rust test uses
typed probe fields to compare these results with calls into this checkout:

| Python consumer | Result |
| --- | --- |
| `controller/media_optimization_worker.py` `_probe` → `_signature` | File size, video codec/dimensions/pixel format, ordered audio codec/language/channels/sample rate and subtitle codec/forced/hearing-impaired flags match. |
| `controller/media_hls.py` `hls_subtitle_burn_in_support` | SubRip accepted with verified SDR; rejected with video absent. |
| `controller/routing/ffmpeg_executor.py` `_verify_container` | `mkv` accepted; `mp4` rejected. |
| Same executor, `_verify_expected_format` | H.264 at 10.04 fps accepted; 10.06 rejected. At 10 fps, evidence aged 48 hours rejected. First-track AAC accepted; FLAC rejected despite being default. |

The scan checks a projection of the optimization worker's raw ffprobe signature.
`MediaPresentationFormat` lacks the chapter fingerprint and raw `avg_frame_rate`
rational; duration is in milliseconds. Replacing that scan wholesale would lose
information. The HLS check covers the track decision only. Library indexing,
offer authorization, packaging and playback were outside this test.

## Remaining interfaces

There is no Rust video-streams consumer of `MediaPresentationFormat` here.
The Python executor compares a routing `Format` (a `MediaType`, target track
and optional subtitle bundle/selection) with an observed presentation and
checks property evidence. The shared crate supplies observations and freshness;
the routing owner still needs the target model and verification policy. The
test implements only the declared cases above.

`ozma-encode/src/registry.rs` takes a requested `ozma_protocol::MediaFormat`
in `EncoderRegistry::select`. That requires a codec enum, integer fps, target
kbps, color and boolean HDR. A probe reports a codec string, fractional fps,
optional source bps and potentially unknown HDR, plus tracks and evidence.
Choosing output settings requires explicit policy. `EncoderProbe::probe` takes
an `EncodeCapability` and returns backend evidence (`ProbeResult`); it cannot
verify a file. No encoder was selected or hardware probed.

## Reproduce from the checkout root

Requires a populated Cargo cache, sibling Python environment, ffprobe and
FFmpeg with lavfi, libx264, AAC, FLAC and SubRip. No network or GPU required.

```sh
export PATH="$PWD/../ozma/.venv/bin:$PATH" CARGO_BUILD_JOBS=2
cargo test --offline --locked --manifest-path tools/media-probe-consumer/Cargo.toml
```

Local result (2026-12-24): **1 passed, 0 failed**.
