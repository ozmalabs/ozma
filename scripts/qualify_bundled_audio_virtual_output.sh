#!/usr/bin/env bash
set -euo pipefail

for tool in ffprobe mpv pactl parec timeout python3; do
    command -v "$tool" >/dev/null || {
        printf 'Required tool is missing: %s\n' "$tool" >&2
        exit 2
    }
done

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
media_root="$repo_root/controller/static/demo_tracks"
work_dir=$(mktemp -d /tmp/ozma-bundled-audio.XXXXXX)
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

module_id=$(pactl load-module module-null-sink \
    sink_name=ozma_bundled_audio \
    sink_properties=device.description=OzmaBundledAudio)
if ! pactl list short sinks | awk '$2 == "ozma_bundled_audio" {found=1} END {exit !found}'; then
    printf 'PipeWire/PulseAudio did not expose the bundled-audio virtual sink.\n' >&2
    exit 1
fi

count=0
for source in "$media_root"/*.flac; do
    [[ -f "$source" ]] || continue
    count=$((count + 1))
    probe="$work_dir/$(basename "$source").ffprobe.json"
    ffprobe -v error -show_entries \
        format=filename,format_name,duration,size:format_tags=title,artist,album \
        -show_entries \
        stream=codec_name,sample_rate,channels,channel_layout,bits_per_sample,bits_per_raw_sample \
        -of json "$source" > "$probe"
    python3 - "$probe" <<'PY'
import json
from pathlib import Path
import sys

data = json.loads(Path(sys.argv[1]).read_text())
streams = data.get("streams", [])
fmt = data.get("format", {})
if len(streams) != 1:
    raise SystemExit(f"Expected one audio stream, got {len(streams)}")
stream = streams[0]
if (
    stream.get("codec_name") != "flac"
    or stream.get("sample_rate") != "48000"
    or stream.get("bits_per_raw_sample") != "24"
    or stream.get("channels") not in {2, 4}
    or not 20 <= float(fmt.get("duration", 0)) <= 30
):
    raise SystemExit(f"Bundled FLAC profile did not match the reviewed scope: {data}")
print(
    "Metadata: "
    f"codec={stream['codec_name']} rate={stream['sample_rate']} Hz "
    f"channels={stream['channels']} layout={stream.get('channel_layout')} "
    f"depth={stream['bits_per_raw_sample']} bit duration={float(fmt['duration']):.2f} s "
    f"title_tags={bool(fmt.get('tags', {}).get('title'))}"
)
PY

    raw="$work_dir/$(basename "$source").raw"
    (timeout 6 parec --device=ozma_bundled_audio.monitor --format=s16le \
        --rate=48000 --channels=2 > "$raw") &
    capture_pid=$!
    sleep 0.25
    mpv --no-config --really-quiet --no-terminal --vo=null --ao=pulse \
        --audio-device=pulse/ozma_bundled_audio --end=4 "$source"
    wait "$capture_pid" || true
    capture_pid=""
    python3 - "$raw" "$(basename "$source")" <<'PY'
from array import array
import math
from pathlib import Path
import sys

path = Path(sys.argv[1])
samples = array("h")
raw = path.read_bytes()
samples.frombytes(raw[:len(raw) - len(raw) % 2])
if len(samples) < 48_000 * 2:
    raise SystemExit(f"Virtual output capture is too short for {sys.argv[2]}.")
peak = max(abs(sample) for sample in samples)
rms = math.sqrt(sum(sample * sample for sample in samples) / len(samples))
active_samples = sum(sample != 0 for sample in samples)
if rms < 50 or peak < 500 or active_samples < 100_000:
    raise SystemExit(
        f"Virtual output did not capture a useful audio signal for {sys.argv[2]}: "
        f"RMS={rms:.1f}, peak={peak}, active={active_samples}"
    )
print(
    f"Virtual output: {sys.argv[2]} RMS={rms:.1f}, peak={peak}, "
    f"active_samples={active_samples}"
)
PY
done

if [[ "$count" -ne 4 ]]; then
    printf 'Expected four bundled FLAC files; found %s.\n' "$count" >&2
    exit 1
fi
printf 'Qualified %s bundled FLAC profiles through the virtual audio sink.\n' "$count"
printf 'Probe and PCM artifacts: %s\n' "$work_dir"
