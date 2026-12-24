# L-media-probe: provisional consumer check

`tools/media-probe-consumer` links `ozma-media-probe` by path in its own
Cargo workspace. Its library exposes `ExpectedPresentation::verify(&observed, at)`
to the test harness. There is no production registration. Production linkage and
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

## Expected presentation and differential checks

`ExpectedPresentation::from_routing_format(value)` takes a `serde_json::Value`
from Python `Format.to_dict()`. It requires exactly one matching `video`
(schema 3) or `audio` (schema 2) payload and rejects extra envelope fields.
It decodes the probe library's track types, lifts the track's `container`
to the presentation constraint and projects `_required_fields`, codec and
video frame rate into the typed verifier. Call `target.verify(&observed, at)`
on the result. Only observed evidence can satisfy the checks. As in the
executor, target stream index, language and default flag do not select audio.
Bitrate, lossy and other fields outside these checks are not verified.
The track deserializers tolerate unknown nested keys; this adapter assumes
Python serializer output and does not validate arbitrary routing documents.

`src/lib.rs` accepts independent `Option<ExpectedVideo>`, `Option<ExpectedAudio>`
and `Option<String>` container constraints. All supplied constraints must pass;
an empty target checks nothing. A failure identifies the component, property
and reason (missing track, unknown value or evidence, expired evidence, or
mismatch). The caller supplies one UTC instant. The comparison tests check
accept/reject parity, not Python exception text or violation ordering.

Video requires codec and bit depth. Positive dimensions and frame rate add
checks (absolute rate tolerance 0.05 fps). Declared profile, level, pixel,
color, chroma and HDR properties require exact values and fresh evidence.
Audio checks the first track's codec, sample rate, channels and any requested
profile/layout. Only `pcm` and `flac` targets require audio bit depth. Container
checks use the presentation's evidence and the executor's substring aliases.

`tests/reference.py` calls both executor helpers on each supported target,
checks the combined decision against an explicit expectation and sends the
actual serialized `Format` to Rust. Rust uses its own file probe for unchanged
cases. For controlled variants it reads the Python observation supplied with
the target. These include a reversed audio order, missing tracks, missing or
untimestamped evidence, isolated expiry, and changed codec/container values
for H.265/HEVC, PCM, MOV/MP4/M4V, MPEG-TS and Ogg comparisons. A synthetic
3840×2160 HEVC Main 10 observation at 24000/1001 fps exercises HDR10 color,
depth, chroma, mastering-display and content-light constraints. The variants
exercise matching rules only. They establish no conversion or playback support.

The adapter refuses seven serialized targets before verification. Python's
`_verify_expected_format` accepts the matching standalone subtitle, matching
video subtitle bundle, selected subtitle bundle and audio marked schema 3.
It rejects a declared empty bundle against this file, missing video payload
and mixed media. Rust also rejects four malformed inputs: mismatched tag,
two payloads, selection without a bundle and incomplete audio.

## Remaining interfaces

There is no Rust video-streams consumer of `MediaPresentationFormat` here.
The Python executor compares a routing `Format` (a `MediaType`, target track
and optional subtitle bundle/selection) with an observed presentation and
checks property evidence. The isolated API covers video, audio and container
constraints. Routing ownership, subtitle bundles and selection, track
preservation, and transform execution remain outside this API.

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
cargo clippy --offline --locked --all-targets --manifest-path tools/media-probe-consumer/Cargo.toml -- -D warnings
```

Local result (2026-12-24): **1 integration test passed, 0 failed**; Clippy passed.
All 74 supported executor decisions agreed (20 independent file comparisons
and 54 supplied observations, including the aged probe). The seven scope
refusals and four malformed inputs are counted separately.
