# Offline subtitle selection and WebVTT parity

From `ozma-media-parity`, with the controller Python environment, FFmpeg,
ffprobe and cached Cargo dependencies:

```sh
export PATH=/applications/data/projects/ozmadev/ozma/.venv/bin:$PATH CARGO_BUILD_JOBS=2
cargo test --locked --offline --test hls_subtitles --test hls_delivery -- --test-threads=2
cargo clippy --locked --offline --test hls_subtitles --test hls_delivery -- -D warnings
```

`hls_jobs::subtitles::Fixture::synthetic()` starts the fixed Python generator in
isolated mode with a private working directory. No argument selects a path,
URL, media source, output directory or command. Python muxes a four-second
Matroska file from generated video, tone, two timed-text tracks and a synthetic
PGS clear-display packet. The video and audio precede the subtitles so stream
indices differ from subtitle ordinals.

| Absolute index | Language | Codec | Expected result |
| --- | --- | --- | --- |
| 2 | eng | SubRip | English WebVTT with a multiline cue |
| 3 | fra | ASS | French WebVTT with accented text |
| 4 | jpn | HDMV PGS | Unsupported image format |

The Python generator uses `controller.routing.probe.probe_local_file` for the
inventory. It remuxes each text stream to a single sidecar, runs the controller
FFmpeg executor's `subtitle_convert` command and checks cue preservation with
the executor's packet verifier. The generator returns the synthetic container
bytes and separate reference observations. Rust probes the container itself
and maps the selected absolute stream directly to FFmpeg's WebVTT encoder.
The tests compare inventory, selection outcomes, playlist bytes and WebVTT
bytes, including two exact cue intervals.

The selection policy and single-segment HLS playlist are fixture conventions.
An index, an exact language tag or both must identify one track. Conflicting
criteria, unknown languages, video/audio indices and absent selectors fail.
The bundle contains `index.m3u8` and `captions.vtt` for the four-second VOD.
Only these literal names can be read. No production route, subtitle burn-in or
image-to-text conversion is exercised.

## Discovery and playback

The [authenticated HLS listener](hls-delivery.md) serves a caption-enabled
`master.m3u8` for the recovered single-variant package. `captioned_master`
adds two `EXT-X-MEDIA:TYPE=SUBTITLES` entries to the `subs` group and links
the video variant with `SUBTITLES="subs"`. English (`en`) is the default;
French (`fr`) is selectable. Their relative URIs use the fixture stream tags
`subtitles/eng/index.m3u8` and `subtitles/fra/index.m3u8`. Both bundles must
belong to the active session grant. The sealed package is unchanged. The
test-only `raw-master.m3u8` alias separately checks the original master over
authenticated HTTP byte for byte against the recovered file.

The client reads the variant's group, selects French and English by language,
and follows the advertised playlist and WebVTT URIs with a bearer JWT. It
checks the language-specific cue text, MIME, private caching, `nosniff`, missing
credentials, another viewer, unlisted languages and names, and revocation.

FFmpeg reads a private copy of the HTTP bodies using only the file protocol.
It decodes video and audio through the caption-enabled master. FFmpeg 6.1.1's
HLS demuxer skips external subtitle groups when opening the master, so the
test opens each client-selected subtitle playlist separately, decodes and
re-encodes its cues, and compares the WebVTT bytes. This checks discovery and
decoding separately. It does not verify browser rendering or synchronization
with video; captions come from a separate four-second synthetic fixture.

## Optional Chromium timing check

With Playwright available to `/usr/bin/python3` and Chromium installed, run
`OZMA_TEST_CHROMIUM_CAPTIONS=1 cargo test --locked --offline --test hls_delivery recovered_hls_over_authenticated_host`
in the parity crate. The helper converts the two downloaded TS segments to
VP8/Opus WebM for software playback and loads the downloaded WebVTT files
as native text tracks on an offline page. After starting playback it pauses,
switches languages and verifies active cues at 0.1, 0.7, 1.6, 3 and 3.9 seconds
for each language. This checks text and cue gaps on the converted timeline.
It does not measure display latency, inspect pixels or test native HLS demuxing.

## Bounds and cleanup

The source is capped at 1 MiB. The Python response is bounded at 2 MiB and
the Rust probe at 64 KiB. Conversion has a 12-second deadline. The combined
playlist and caption budget is at most 64 KiB; Rust reads at most one byte
beyond the remaining budget from the encoder pipe. Tests check an exact fit
and a one-byte overflow for each language. A private staging directory is
renamed only after source identity and grant checks. Reads recheck the pinned
grant, reject symlinks and hard links, and validate contents. Tests revoke the
grant before publication and after successful reads, modify the source and
captions, try traversal names, and check cleanup on failure and handle drop.
