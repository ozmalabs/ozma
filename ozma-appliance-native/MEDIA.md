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

## Headless Linux check

From this crate, generate a synthetic 1.2-second test pattern and tone. The
test uses a mock window and a private ALSA configuration containing only a
file sink backed by a discard PCM. It checks PCM size and nonzero samples,
video, pacing, conversion, invalid paths and cancellation. No audio hardware,
audio server, microphone or display is required. Run in a fresh directory:

```sh
set -eu
d=$(mktemp -d)
rustc --edition=2021 -O src/media/check.rs -o "$d/check"
cd "$d"
ffmpeg -v error -f lavfi -i testsrc2=size=240x180:rate=15 -f lavfi -i sine=frequency=500 -t 1.2 -c:v mpeg4 -c:a aac av.mp4
ffmpeg -v error -i av.mp4 -an -c copy video.mp4 -vn audio.wav
ALSA_CONFIG_PATH="$PWD/virtual.conf" OZMA_MEDIA_AUDIO=null ./check av.mp4 video.mp4 audio.wav
```
