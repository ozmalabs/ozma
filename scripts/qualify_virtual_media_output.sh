#!/usr/bin/env bash
set -euo pipefail

for tool in ffmpeg mpv xvfb-run pactl parec timeout import python3; do
    command -v "$tool" >/dev/null || {
        printf 'Required tool is missing: %s\n' "$tool" >&2
        exit 2
    }
done

media_dir=$(mktemp -d /tmp/ozma-av-virtual.XXXXXX)
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
module_id=""
capture_pid=""
cleanup() {
    if [[ -n "$capture_pid" ]]; then
        kill "$capture_pid" 2>/dev/null || true
    fi
    if [[ -n "$module_id" ]]; then
        pactl unload-module "$module_id" >/dev/null 2>&1 || true
    fi
    rm -rf -- "$media_dir"
}
trap cleanup EXIT

ffmpeg -hide_banner -loglevel error \
    -f lavfi -i 'color=c=black:s=640x360:r=30' \
    -f lavfi -i 'aevalsrc=0.8*sin(2*PI*440*t)*between(t\,1\,4):s=48000:d=15' \
    -vf "drawbox=x=240:y=120:w=160:h=120:color=white:t=fill:enable='between(t,1,4)'" \
    -t 15 -c:v libx264 -pix_fmt yuv420p -c:a aac -b:a 128k -shortest \
    -y "$media_dir/av-test.mp4"

module_id=$(pactl load-module module-null-sink \
    sink_name=ozma_media_virtual \
    sink_properties=device.description=OzmaMediaVirtual)
if ! pactl list short sinks | awk '$2 == "ozma_media_virtual" {found=1} END {exit !found}'; then
    printf 'PipeWire/PulseAudio did not expose the virtual sink.\n' >&2
    exit 1
fi

(timeout 7 parec --device=ozma_media_virtual.monitor --format=s16le \
    --rate=48000 --channels=2 > "$media_dir/audio.raw") &
capture_pid=$!
sleep 0.3
xvfb-run -a -s '-screen 0 640x360x24' sh -c '
    mpv --no-config --vo=x11 --ao=pulse \
        --audio-device=pulse/ozma_media_virtual --really-quiet --no-terminal \
        --input-ipc-server="$2/mpv.sock" \
        "$1" >/dev/null 2>&1 &
    player=$!
    python3 "$3/scripts/capture_mpv_avsync.py" "$2/mpv.sock" "$2/frame.png"
    python3 "$3/scripts/qualify_mpv_seek_resume.py" "$2/mpv.sock" 8
    wait "$player"
' sh "$media_dir/av-test.mp4" "$media_dir" "$repo_root"
wait "$capture_pid" || true
capture_pid=""

python3 - "$media_dir" <<'PY'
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
active = [index for index, sample in enumerate(left) if abs(sample) > 100]
if not active:
    raise SystemExit("Virtual audio sink captured no signal.")
first, last = active[0], active[-1]
signal = left[first:last + 1]
crossings = sum(1 for a, b in zip(signal, signal[1:]) if a <= 0 < b)
frequency = crossings / ((last - first) / 48_000)

frame = subprocess.run(
    ["ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(root / "frame.png"),
     "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"],
    check=True, stdout=subprocess.PIPE,
).stdout
width, height = 640, 360
pixels = memoryview(frame)
region = [
    (y * width + x) * 3
    for y in range(120, 240) for x in range(240, 400)
]
white_mean = sum(sum(pixels[offset:offset + 3]) / 3 for offset in region) / len(region)
if white_mean < 240:
    raise SystemExit("Virtual display capture did not contain the expected white test region.")
if rms < 100 or not 400 <= frequency <= 480:
    raise SystemExit("Virtual audio sink capture did not match the 440 Hz test signal.")
print(f"Video frame: {width}x{height}; test-region mean={white_mean:.1f}/255")
print(f"Audio monitor: RMS={rms:.1f}; frequency={frequency:.2f} Hz")
print("Captured audio and video checks passed; temporary artifacts are removed on exit.")
PY
