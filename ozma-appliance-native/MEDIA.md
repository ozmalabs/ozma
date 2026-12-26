# Native local playback

`ozma-appliance-native --media /path/to/authorised.mp4` plays the first video
track (excluding cover art) and first audio track. Back or Quit stops playback.
Audio-only playback has a black screen. No pause, seeking or track selection.
The caller must select a trusted, authorised local file. Never pass a controller
field or a remote peer's filename directly to `play`. The OS user's read access
is the only filesystem permission check. Use a trusted PATH and audio config.

Install matching `ffprobe` and `ffmpeg` on the target PATH (tested with FFmpeg
6.1 on Linux). Both need the seekable `fd:` input protocol; FFmpeg also needs
`-readrate_initial_burst`, raw RGBA pipe output, the selected codecs and audio
output driver. The Rust module has no new link dependencies. Helpers are not
bundled. A target without these tools, e.g. a stock TV, needs separately
provisioned compatible binaries before it can play files. Missing helpers,
unsupported files and failed output return errors; helper diagnostics go to
stderr. Both tools read the same open regular file via stdin with only `fd`
allowed for input. Supported demuxers include MP4/MOV, Matroska/WebM, AVI,
Ogg, WAV, FLAC, MP3, AAC and MPEG/TS. URLs and playlists are outside this API.

`OZMA_MEDIA_AUDIO` selects `alsa` (default PCM), `pulse` (default server), or
`null` (ALSA null PCM for silent testing). Video-only files skip audio entirely.
One real-time FFmpeg process drives both streams from input timestamps. Audio
uses the `ozma-playback` 48 kHz stereo S16_LE convention with timestamp-aware
resampling. Video uses a 30 fps timeline and fits the display aspect ratio into
1280×720. The UI takes the latest complete frame, dropping stale frames if
rendering falls behind. Device latency and decoder buffering can affect lip
sync; there is no hardware clock feedback. Back, Quit and window errors kill
and reap the active helper and join the pipe reader.

For scenes and remote video, `media::rgba_to_argb(&frame.to_rgba(), &mut pixels)`
accepts the packed output of `ozma_decode::DecodedVideoFrame`. Supply exactly
width × height destination words. Alpha is forced opaque; scaling and placement
belong to the caller. The standalone build avoids pulling in the Ozma desktop
ALSA, PipeWire and OpenH264 dependencies.

## Optional receiver gain

`ozma-appliance-native --media FILE --picture PLAN.json` calls
`media::play_with_picture(path, plan_path, window)`. Use a trusted local JSON
file (up to 4 MiB). Example, with placeholder file metadata:

```json
{"version":1,"content":{"dynamic_range":"sdr","size_bytes":123456,"mtime_ns":1700000000123456789},
 "output":{"owner":"receiver","effect":"sdr_gain","gain":0.9},
 "timeline":[{"start_s":0.0,"end_s":2.0,"gain":0.95}]}
```

Use the exact integer `st_size` and `st_mtime_ns` from Linux `os.stat(FILE)`.
They guard against stale plans; keep the file unchanged during playback.
Extra fields are ignored. Invalid plans and unsupported streams fail before
playback. FFprobe must report an explicit SDR transfer for `V:0` (BT.709,
SMPTE 170M, BT.470BG/M or sRGB). BT.2020/ICtCp tags and stream side data
other than a display matrix are rejected conservatively. This check relies
on stream metadata and cannot detect incorrectly tagged footage.

All gains must be in [0.6, 1.0]. Supply an ordered array of non-overlapping
`[start_s,end_s)` intervals with nonnegative start and positive duration, or
`[]` for constant gain. Each interval replaces the output gain; gaps use the
output gain. The first frame starts at its target. Changes are limited to
0.02 per 30 fps frame, including dropped frames. A lookup table scales RGB
code values once during local video conversion. Audio, UI, remote frames and
TV settings are unaffected. Omitting `--picture` skips all picture checks.

### Optional HDR10 preview on the SDR surface

From the repository root, for a trusted local plain HDR10 file:

```sh
python3 -m controller.picture_policy movie.mkv --cache-dir ./picture-cache --sdr-preview > preview.json
ozma-appliance-native/target/debug/ozma-appliance-native --media movie.mkv --picture preview.json
```

Only a version 1 receiver `pq_to_sdr` plan with SDR context, 203-nit diffuse
white, shoulder mapping, unity gain and an empty timeline enables this path.
The unprocessed preference bypasses it. File identity and `V:0` are checked
again. The receiver requires limited-range `yuv420p10le`, BT.2020 non-constant
luminance, BT.2020 primaries and ST 2084 transfer. Unknown stream side data
is rejected. Incorrect tags or HDR10+ metadata appearing only midstream may
escape stream inspection. Exclude dynamic HDR, Dolby Vision and HLG sources.

FFmpeg needs `zscale` for full-range planar 10-bit G/B/R conversion. Rust
uses lookup tables for PQ decoding and sRGB encoding, transforms linear
BT.2020 to linear sRGB and applies the shared RGB shoulder once. VIDAA's
GLES3 presenter can instead upload the three planes into a persistent R16UI
texture array and perform the same transform in the fragment shader. It
restores the UI program before swapping. GPU failure falls back to the CPU
and DirectFB unless GPU use is required. FFmpeg still decodes, scales and
converts YUV on the existing 1280×720, 30 fps playback path. The window
receives opaque 8-bit SDR pixels. No native HDR signalling is attempted.

Test the actual GLES program offscreen on x86-64 Linux with Mesa installed:

```sh
__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
  LIBGL_ALWAYS_SOFTWARE=1 LP_NUM_THREADS=1 cargo test --no-default-features \
  --features vidaa offscreen_pq -- --ignored --nocapture
```

Check the renderer line. The test compares two 1920×1080 pbuffer readbacks
against the CPU path and verifies the transition back to UI drawing. Both
llvmpipe and a GTX 1660 SUPER differed by at most one 8-bit code in local
tests. The Mali path needs a separate physical trial.

After a debug build, run `xvfb-run -a -s '-screen 0 1280x720x24' python3 -B check_pq.py`
from this directory with ImageMagick, libaom and libx264 available. This checks
synthetic MP4 and Matroska output against grayscale and colour references and
rejects a mismatched SDR signal. The fixture contains no audio.

## Headless Linux check

From this crate, generate a synthetic 1.2-second test pattern and tone. The
test uses a mock window and a private ALSA configuration containing only a
file sink backed by a discard PCM. It checks PCM size and nonzero samples,
video, pacing, conversion, invalid paths and cancellation. It compares the
same white frames before and after gain, checks the ramp and identical PCM,
and rejects stale plans, invalid gains, PQ and unknown transfer. No audio hardware,
audio server, microphone or display is required. Run in a fresh directory:

```sh
set -eu
d=$(mktemp -d)
cat > "$d/Cargo.toml" <<EOF
[package]
name = "check-media"
version = "0.1.0"
edition = "2021"
[dependencies]
serde_json = "1"
[[bin]]
name = "check"
path = "$PWD/src/media/check.rs"
EOF
cd "$d"
ffmpeg -v error -f lavfi -i color=white:size=240x180:rate=15 -f lavfi -i sine=frequency=500 -t 1.2 -c:v mpeg4 -color_trc bt709 -colorspace bt709 -color_primaries bt709 -c:a aac av.mp4
ffmpeg -v error -i av.mp4 -an -c copy video.mp4 -vn audio.wav -an -c copy -color_trc smpte2084 pq.mp4 -an -c copy -color_trc unknown unknown.mp4
ALSA_CONFIG_PATH="$PWD/virtual.conf" OZMA_MEDIA_AUDIO=null cargo run --release -- av.mp4 video.mp4 audio.wav pq.mp4 unknown.mp4
```
