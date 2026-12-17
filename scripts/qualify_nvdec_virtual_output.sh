#!/usr/bin/env bash
set -euo pipefail

for tool in ffmpeg ffprobe mpv xvfb-run pactl parec timeout python3 rg; do
    command -v "$tool" >/dev/null || {
        printf 'Required tool is missing: %s\n' "$tool" >&2
        exit 2
    }
done

work_dir=$(mktemp -d /tmp/ozma-nvdec-output.XXXXXX)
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
}
trap cleanup EXIT

profile=${OZMA_NVDEC_PROFILE:-h264}
case "$profile" in
    h264)
        video_args=(-c:v libx264 -preset ultrafast -crf 18 -pix_fmt yuv420p)
        expected_codec=h264
        expected_profile='Constrained Baseline'
        expected_pixel_format=yuv420p
        expected_cuda_format='cuda[nv12]'
        expected_cuda_format_pattern='cuda\[nv12\]'
        ;;
    hevc-main10)
        video_args=(-c:v libx265 -preset ultrafast -crf 20 -pix_fmt yuv420p10le
            -x265-params pools=1:frame-threads=1:log-level=error)
        expected_codec=hevc
        expected_profile='Main 10'
        expected_pixel_format=yuv420p10le
        expected_cuda_format='cuda[p010]'
        expected_cuda_format_pattern='cuda\[p010\]'
        ;;
    vp9-profile0)
        video_args=(-c:v libvpx-vp9 -deadline realtime -cpu-used 8 -row-mt 1
            -b:v 0 -crf 30 -pix_fmt yuv420p)
        expected_codec=vp9
        expected_profile='Profile 0'
        expected_pixel_format=yuv420p
        expected_cuda_format='cuda[nv12]'
        expected_cuda_format_pattern='cuda\[nv12\]'
        ;;
    vp9-profile2)
        video_args=(-c:v libvpx-vp9 -profile:v 2 -deadline realtime -cpu-used 8 -row-mt 1
            -b:v 0 -crf 32 -pix_fmt yuv420p10le)
        expected_codec=vp9
        expected_profile='Profile 2'
        expected_pixel_format=yuv420p10le
        expected_cuda_format='cuda[p010]'
        expected_cuda_format_pattern='cuda\[p010\]'
        ;;
    *)
        printf 'Unsupported OZMA_NVDEC_PROFILE: %s (use h264, hevc-main10, vp9-profile0, or vp9-profile2).\n' "$profile" >&2
        exit 2
        ;;
esac

ffmpeg -hide_banner -loglevel error \
    -f lavfi -i 'color=c=black:s=640x360:r=30' \
    -f lavfi -i 'aevalsrc=0.8*sin(2*PI*440*t)*between(t\,1\,4):s=48000:d=15' \
    -vf "drawbox=x=240:y=120:w=160:h=120:color=white:t=fill" \
    -t 15 "${video_args[@]}" -c:a aac -b:a 128k -shortest \
    -y "$work_dir/av-test.mp4"
python3 - "$work_dir/av-test.mp4" "$expected_codec" "$expected_profile" \
    "$expected_pixel_format" <<'PY'
import json
import subprocess
import sys

path, expected_codec, expected_profile, expected_pixel_format = sys.argv[1:]
result = subprocess.run(
    ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
     "stream=codec_name,profile,pix_fmt", "-of", "json", path],
    check=True, text=True, stdout=subprocess.PIPE,
)
streams = json.loads(result.stdout).get("streams", [])
if len(streams) != 1:
    raise SystemExit(f"Expected exactly one generated video stream: {streams}")
video = streams[0]
actual = (video.get("codec_name"), video.get("profile"), video.get("pix_fmt"))
expected = (expected_codec, expected_profile, expected_pixel_format)
if actual != expected:
    raise SystemExit(f"Generated fixture profile mismatch: expected={expected}, actual={actual}")
print(f"ffprobe fixture: codec={actual[0]}, profile={actual[1]}, pixel_format={actual[2]}")
PY

module_id=$(pactl load-module module-null-sink \
    sink_name=ozma_nvdec_virtual \
    sink_properties=device.description=OzmaNvdecVirtual)
if ! pactl list short sinks | awk '$2 == "ozma_nvdec_virtual" {found=1} END {exit !found}'; then
    printf 'PipeWire/PulseAudio did not expose the virtual sink.\n' >&2
    exit 1
fi

(timeout 16 parec --device=ozma_nvdec_virtual.monitor --format=s16le \
    --rate=48000 --channels=2 > "$work_dir/audio.raw") &
capture_pid=$!
sleep 0.3
xvfb-run -a -s '-screen 0 640x360x24' sh -c '
    mpv --no-config --vo=gpu --gpu-api=opengl --hwdec=nvdec --ao=pulse \
        --audio-device=pulse/ozma_nvdec_virtual --really-quiet --no-terminal \
        --log-file="$2/mpv.log" --input-ipc-server="$2/mpv.sock" \
        "$1" >/dev/null 2>&1 &
    player=$!
    python3 "$3/scripts/capture_mpv_avsync.py" "$2/mpv.sock" "$2/frame.png" mpv
    python3 "$3/scripts/qualify_mpv_seek_resume.py" "$2/mpv.sock" 8
    wait "$player"
' sh "$work_dir/av-test.mp4" "$work_dir" "$repo_root"
wait "$capture_pid" || true
capture_pid=""

if ! rg -q 'Using hardware decoding \(nvdec\)' "$work_dir/mpv.log" \
        || ! rg -q "Decoder format: 640x360 .*${expected_cuda_format_pattern}" "$work_dir/mpv.log" \
        || ! rg -Fq "VO: [gpu] 640x360 $expected_cuda_format" "$work_dir/mpv.log"; then
    printf 'mpv did not use NVDEC surfaces for virtual-output playback.\n' >&2
    rg -n 'hardware decoding|nvdec|VO:' "$work_dir/mpv.log" | tail -30 || true
    exit 1
fi

python3 - "$work_dir" "$profile" "$expected_cuda_format" <<'PY'
from array import array
import math
from pathlib import Path
import subprocess
import sys

root = Path(sys.argv[1])
profile = sys.argv[2]
cuda_format = sys.argv[3]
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
    raise SystemExit("NVDEC virtual-display capture missed the expected white test region.")
if rms < 100 or not 400 <= frequency <= 480:
    raise SystemExit("Virtual audio capture did not match the expected 440 Hz test signal.")
print(f"mpv log confirms NVDEC hardware decoding for {profile} to {cuda_format} at 640x360.")
print(f"Virtual display: {width}x{height}; test-region mean={white_mean:.1f}/255")
print(f"Virtual audio monitor: RMS={rms:.1f}; frequency={frequency:.2f} Hz")
print(f"Artifacts: {root}")
PY
