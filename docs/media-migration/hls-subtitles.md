# Offline subtitle selection and WebVTT parity

From `ozma-media-parity`, with the controller Python environment, FFmpeg,
ffprobe and cached Cargo dependencies:

```sh
export PATH=/applications/data/projects/ozmadev/ozma/.venv/bin:$PATH CARGO_BUILD_JOBS=2
cargo test --locked --offline --test hls_subtitles
cargo clippy --locked --offline --test hls_subtitles -- -D warnings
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
Only these literal names can be read. No production route, player integration,
subtitle burn-in or image-to-text conversion is exercised.

The [authenticated HLS listener](hls-delivery.md) serves each playlist and
caption under `subtitles/{language}/` for the bound viewer. It checks MIME,
private caching, `nosniff`, missing credentials, another viewer, unlisted
languages and names, and revocation of the shared grant. The captions come
from a separate timed synthetic fixture. They are addressed explicitly and
are not advertised in the recovered video master playlist.

The source is capped at 1 MiB. The Python response is bounded at 2 MiB and
the Rust probe at 64 KiB. Conversion has a 12-second deadline. The combined
playlist and caption budget is at most 64 KiB; Rust reads at most one byte
beyond the remaining budget from the encoder pipe. Tests check an exact fit
and a one-byte overflow for each language. A private staging directory is
renamed only after source identity and grant checks. Reads recheck the pinned
grant, reject symlinks and hard links, and validate contents. Tests revoke the
grant before publication and after successful reads, modify the source and
captions, try traversal names, and check cleanup on failure and handle drop.
