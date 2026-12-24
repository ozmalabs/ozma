# L-media-probe qualification — 2026-12-24

**Local library checks passed** in `ozma-integration-20261218` (base `f3b6ccfe9`).
Default: **19 passed** (11 unit, 8 integration), 4 ignored. Pinned ignored
run: **4 passed**. Total: **23 distinct tests, zero failures**, zero doctests.
The hosted CI selection also passed locally: **3 of the 4 ignored tests**
ran, giving **22 distinct tests** with the default suite.
This evidence covers the standalone library. Consumer linkage, video-streams
API review, owner sign-off and cutover remain separate decisions.

## Library declaration

`capabilities/media/manifest.json` has no library API table. The machine-readable
declaration is `capabilities/media/overrides.json` → `libraries` →
`ozma-media-probe.api`. `tests/qualification.rs` checks that exact grouped list
and imports all **18** names from the public crate root as an external consumer:

| Python module | Rust exports |
| --- | --- |
| `routing.probe` | `ProbeError`, `run_bounded_output`, `probe_av1_rfc6381_codec`, `probe_local_file` |
| `routing.ffmpeg_provider` | `FfmpegDiscoveryError`, `FfmpegBuildInventory`, `discover_ffmpeg_build` |
| `routing.formats` | `EvidenceBasis`, `EvidenceFreshness`, `PropertyEvidence`, `VideoFormat`, `AudioFormat`, `SubtitleFormat`, `MediaPresentationFormat` |
| `gpu_order` | `uses_nvenc`, `ffmpeg_command_uses_nvenc`, `needs_pci_order`, `nvenc_child_environment` |

`src/lib.rs` also exposes `gpu_order` as a module. The import check verifies
names and visibility; the behavioral tests exercise Rust calling conventions.
The locked Cargo tree contains neither `ozma-media` nor `ozma-encode`.
The checked-in generated `capabilities/media/contract.md` lists the first 14
symbols only. `capabilities/index.json` still records `contract_requirement_dropped:
false` for this edge. These results do not resolve that migration state.

## Comparison decisions and limits

- `tests/reference.py` imports the checkout's `controller.routing` implementations.
  Python generates two temporary Matroska files using local software encoders.
  Both implementations inspect each same file with a fixed observation time
  (2026-12-15 00:00 UTC) and 24-hour evidence lifetime. **Both complete
  `to_dict()` values matched** as JSON, including file size/mtime revisions,
  track order, evidence and omitted fields. The first case repeats M0's 64×36
  H.264, mono AAC and forced English SubRip recipe. The second adds default
  French FLAC audio and a French hearing-impaired subtitle using the same
  synthetic sources. No live comparison fields are masked.
- Both discovery calls resolved `/usr/bin/ffmpeg` and returned identical full
  inventories: `6.1.1-3ubuntu5`, 76 configuration tokens, 223 encoders (including
  `libaom-av1`), 533 decoders and 555 filters. Paths, ordered names, revision
  and execution ID `ffmpeg:/usr/bin/ffmpeg:6.1.1-3ubuntu5+9ce15aba953e8eda`
  matched. Listings alone establish no hardware capability.
- The existing real-media test compares against frozen Python M0 data, replacing
  file-specific source revisions for golden comparisons. It now checks the full
  10-bit RFC 6381 value `av01.0.00M.10` alongside `av01.0.00M.08`. AV1 uses
  frozen expectations; the live Python differential covers AVC and inventory.
  The crate's `tests/fixtures/probe.json` matches `docs/media-migration/m0/fixtures/probe.json`
  byte for byte. The capability copy omits `needs_pci_order` on all three GPU
  vectors; the crate tests use the fuller fixture. GPU tests cover command and
  environment policy only. No network, hardware encoding or service was used.

## Reproduce from the integration checkout root

Use a populated offline Cargo cache, the sibling Python environment, FFmpeg and
ffprobe on PATH with lavfi, libx264, AAC, FLAC, SubRip, libaom-av1 and
`trace_headers`. The default suite already runs FFmpeg discovery. The API
test needs the checkout's overrides file. Select the standalone manifest because
the root workspace does not include this package.

```sh
export PATH="$PWD/../ozma/.venv/bin:$PATH" CARGO_BUILD_JOBS=2
export PYTHON="$(python3 -c 'import sys; print(sys.executable)')"
cargo tree --locked --offline --manifest-path ozma-media-probe/Cargo.toml
cargo test --locked --offline --manifest-path ozma-media-probe/Cargo.toml
# Pinned build (Makefile selection): all four ignored tests
cargo test --locked --offline --manifest-path ozma-media-probe/Cargo.toml -- --ignored
# Hosted CI selection: run the three portable ignored tests
cargo test --locked --offline --manifest-path ozma-media-probe/Cargo.toml -- --ignored --skip frozen_ffmpeg_inventory
```

Only `frozen_ffmpeg_inventory` pins the installed FFmpeg version and the four
M0 configuration and capability counts. Hosted CI skips that test so Ubuntu
package updates can change those values. Both selections always exercise the
8- and 10-bit AV1 checks, M0 AVC/AAC presentation, live multi-track comparisons
and full Python/Rust inventory equality. These still require the listed codecs
and matching probe output. Both selections were tested on the same local build;
an updated Ubuntu package was not exercised here.
