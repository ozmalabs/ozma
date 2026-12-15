# `ozma-media-probe`

Standalone Rust implementation of the media probing and presentation-format
API shared by media and video-streams. This crate has no dependency on
`ozma-media`, `ozma-encode`, the controller capability SDK, or capability IPC.
It runs local `ffprobe`/`ffmpeg` processes with bounded time and output.

The exported surface includes:

- `ProbeError`, `run_bounded_output`, `probe_av1_rfc6381_codec`, and
  `probe_local_file`;
- `FfmpegDiscoveryError`, `FfmpegBuildInventory`, and
  `discover_ffmpeg_build`;
- `uses_nvenc`, `ffmpeg_command_uses_nvenc`, `needs_pci_order`, and
  `nvenc_child_environment` for stable CUDA device ordering on FFmpeg
  processes that use NVENC;
- `EvidenceBasis`, `EvidenceFreshness`, `PropertyEvidence`, `VideoFormat`,
  `AudioFormat`, `SubtitleFormat`, and `MediaPresentationFormat`.

`probe_local_file` accepts a local regular file, an optional ffprobe path,
timeout, evidence lifetime, and observation time. Callers are responsible for
resolving access through their leased library roots before calling it; there
is no RPC or path-provider behavior here. `run_bounded_output` never uses a
shell. The build inventory treats malformed or empty FFmpeg capability tables
as errors, and preserves hyphenated names such as `libaom-av1`.
`needs_pci_order` is a pure predicate for process runners that construct child
environments themselves; it does not copy or inspect the process environment.
`nvenc_child_environment` copies the process environment and sets
`CUDA_DEVICE_ORDER=PCI_BUS_ID` only when the selected encoder or FFmpeg argv
uses NVENC. Callers may supply an environment map for deterministic use or
testing; otherwise it copies the current process environment. It never
modifies the parent environment. `uses_nvenc` uses an ASCII
case-insensitive suffix check; for FFmpeg's ASCII encoder identifiers this
matches Python's `str.casefold().endswith("_nvenc")`.

Run the library tests with:

```sh
cargo test --manifest-path ozma-media-probe/Cargo.toml
```

The test suite compares the HDR/track parser output byte-structure-equivalently
with the Python reference fixture. The real FFmpeg/AV1 qualification requires
local `ffmpeg`, `ffprobe`, and `libaom-av1` and is marked ignored in the default
suite; run it with:

```sh
cargo test --manifest-path ozma-media-probe/Cargo.toml -- --ignored
```
