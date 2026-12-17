#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
    printf 'Usage: %s OPTIMIZED_MEDIA_FILE\n' "$0" >&2
    exit 2
fi
media_file=$(realpath "$1")
[[ -f "$media_file" ]] || {
    printf 'Optimized media file is unavailable.\n' >&2
    exit 2
}

for tool in ffmpeg ffprobe mpv xvfb-run pactl parec timeout import python3; do
    command -v "$tool" >/dev/null || {
        printf 'Required tool is missing: %s\n' "$tool" >&2
        exit 2
    }
done

artifact_dir=$(mktemp -d /tmp/ozma-optimized-playback.XXXXXX)
sink_name="ozma_optimized_$$"
module_id=""
capture_pid=""
cleanup() {
    if [[ -n "$capture_pid" ]]; then
        kill "$capture_pid" 2>/dev/null || true
    fi
    if [[ -n "$module_id" ]]; then
        pactl unload-module "$module_id" >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT

video_codec=$(ffprobe -v error -select_streams v:0 -show_entries stream=codec_name \
    -of default=noprint_wrappers=1:nokey=1 "$media_file")
audio_codec=$(ffprobe -v error -select_streams a:0 -show_entries stream=codec_name \
    -of default=noprint_wrappers=1:nokey=1 "$media_file")
[[ "$video_codec" == av1 && "$audio_codec" == aac ]] || {
    printf 'Expected an AV1 video stream and an AAC audio stream; got %s/%s.\n' \
        "$video_codec" "$audio_codec" >&2
    exit 1
}

module_id=$(pactl load-module module-null-sink \
    "sink_name=$sink_name" \
    "sink_properties=device.description=OzmaOptimizedMediaVirtual")
if ! pactl list short sinks | awk -v name="$sink_name" '$2 == name {found=1} END {exit !found}'; then
    printf 'PipeWire/PulseAudio did not expose the virtual sink.\n' >&2
    exit 1
fi

(timeout 16 parec --device="$sink_name.monitor" --format=s16le \
    --rate=48000 --channels=2 > "$artifact_dir/audio.raw") &
capture_pid=$!
sleep 0.3
xvfb-run -a -s '-screen 0 640x360x24' sh -c '
    mpv --no-config --vo=x11 --ao=pulse --audio-device="pulse/$2" \
        --loop-file=inf --really-quiet --no-terminal \
        --input-ipc-server="$3/mpv.sock" "$1" >/dev/null 2>&1 &
    player=$!
    python3 "$(dirname "$4")/capture_mpv_avsync.py" "$3/mpv.sock" "$3/frame.png"
    python3 "$(dirname "$4")/qualify_mpv_seek_resume.py" "$3/mpv.sock" 2.2
    wait "$player"
' sh "$media_file" "$sink_name" "$artifact_dir" "$(dirname "${BASH_SOURCE[0]}")/capture_mpv_avsync.py"
wait "$capture_pid" || true
capture_pid=""

python3 - "$artifact_dir" <<'PY'
from array import array
import math
from pathlib import Path
import subprocess
import sys

root = Path(sys.argv[1])
pcm = (root / "audio.raw").read_bytes()
samples = array("h")
samples.frombytes(pcm[:len(pcm) - len(pcm) % 2])
if len(samples) < 48_000 * 2:
    raise SystemExit("Virtual audio sink capture is too short.")
rms = math.sqrt(sum(sample * sample for sample in samples) / len(samples))
left = samples[::2]
window_samples = 48_000
frequencies: list[int | None] = []
for offset in range(0, len(left) - window_samples + 1, window_samples):
    window = left[offset:offset + window_samples]
    window_rms = math.sqrt(sum(sample * sample for sample in window) / len(window))
    if window_rms < 1_000:
        frequencies.append(None)
        continue
    crossings = sum(1 for a, b in zip(window, window[1:]) if a <= 0 < b)
    frequencies.append(crossings)
good_windows = sum(frequency is not None and 430 <= frequency <= 450 for frequency in frequencies)
longest_tone_run = current_tone_run = 0
for frequency in frequencies:
    if frequency is not None and 430 <= frequency <= 450:
        current_tone_run += 1
        longest_tone_run = max(longest_tone_run, current_tone_run)
    else:
        current_tone_run = 0
if rms < 100 or longest_tone_run < 3:
    raise SystemExit(
        "Virtual audio did not contain three consecutive active seconds of the 440 Hz fixture tone: "
        f"{good_windows} windows passed, longest run {longest_tone_run}, RMS {rms:.1f}."
    )

frame = subprocess.run(
    ["ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(root / "frame.png"),
     "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"],
    check=True, stdout=subprocess.PIPE,
).stdout
if len(frame) != 640 * 360 * 3:
    raise SystemExit(f"Virtual display frame has an unexpected size: {len(frame)} bytes.")
pixels = memoryview(frame)
means = [sum(pixels[channel::3]) / (640 * 360) for channel in range(3)]
luma = [
    0.2126 * pixels[offset] + 0.7152 * pixels[offset + 1] + 0.0722 * pixels[offset + 2]
    for offset in range(0, len(pixels), 3)
]
luma_mean = sum(luma) / len(luma)
luma_stddev = math.sqrt(sum((value - luma_mean) ** 2 for value in luma) / len(luma))
if luma_stddev < 10:
    raise SystemExit(f"Virtual display did not capture decoded video detail: luma stddev={luma_stddev:.1f}.")
print(f"Video frame: 640x360 RGB; channel means={','.join(f'{value:.1f}' for value in means)}; luma stddev={luma_stddev:.1f}")
print(f"Audio monitor: RMS={rms:.1f}; 440 Hz windows={good_windows}/{len(frequencies)}; longest consecutive run={longest_tone_run}s")
print(f"Artifacts: {root}")
PY
