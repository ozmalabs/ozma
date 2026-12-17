#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 2 || $# -gt 3 ]]; then
    printf 'Usage: %s VMAF_BIN MODEL_JSON [ARTIFACT_DIR]\n' "$0" >&2
    exit 2
fi
vmaf_bin=$(realpath "$1")
model_file=$(realpath "$2")
artifact_dir=${3:-$(mktemp -d /tmp/ozma-vmaf.XXXXXX)}
mkdir -p "$artifact_dir"

for tool in ffmpeg ffprobe sha256sum python3; do
    command -v "$tool" >/dev/null || {
        printf 'Required tool is missing: %s\n' "$tool" >&2
        exit 2
    }
done
[[ -x "$vmaf_bin" && -f "$model_file" ]] || {
    printf 'VMAF binary or model is unavailable.\n' >&2
    exit 2
}

source="$artifact_dir/source-h264.mp4"
candidate="$artifact_dir/published/work/candidate-av1.mp4"
reference_y4m="$artifact_dir/reference.y4m"
distorted_y4m="$artifact_dir/distorted.y4m"
subtitle="$artifact_dir/fixture.srt"
metadata="$artifact_dir/fixture.ffmeta"
mkdir -p "$artifact_dir/staging" "$artifact_dir/published/work"
cat > "$subtitle" <<'SRT'
1
00:00:00,500 --> 00:00:03,500
OPTIMIZATION TRACK RETENTION
SRT
cat > "$metadata" <<'FFMETA'
;FFMETADATA1
title=Ozma optimization qualification

[CHAPTER]
TIMEBASE=1/1000
START=0
END=2000
title=Opening

[CHAPTER]
TIMEBASE=1/1000
START=2000
END=4000
title=Closing
FFMETA

ffmpeg -hide_banner -loglevel error \
    -f lavfi -i 'testsrc2=size=1920x1080:rate=24:duration=4' \
    -f lavfi -i 'sine=frequency=440:sample_rate=48000:duration=4' \
    -i "$subtitle" -f ffmetadata -i "$metadata" \
    -map 0:v:0 -map 1:a:0 -map 2:s:0 -map_metadata 3 -map_chapters 3 \
    -metadata:s:s:0 language=eng -c:v libx264 -preset medium -crf 18 \
    -pix_fmt yuv420p -color_primaries bt709 -color_trc bt709 \
    -colorspace bt709 -color_range tv -c:a aac -b:a 128k -c:s mov_text -shortest \
    -y "$source"

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
source_sha256=$(sha256sum "$source" | cut -d' ' -f1)
python3 - "$repo_root" "$artifact_dir" "$source" "$source_sha256" "$vmaf_bin" "$model_file" <<'PY'
from pathlib import Path
import shutil
import sys

repo, artifacts, source, source_sha256, vmaf_bin, model = sys.argv[1:]
sys.path.insert(0, repo)
from controller.media_index import MediaIndex
from controller.media_optimization import new_optimization_job
from controller.media_optimization_worker import run_optimization_job

root = Path(artifacts)
index = MediaIndex(root / "media-index.sqlite")
job = new_optimization_job(
    principal_scope="qualification:synthetic", work_id="fixture:1080p-bt709",
    policy_id="qualification:h264-av1", policy_revision="1",
    source_revision=f"sha256:{source_sha256}", source_path=Path(source),
    source_sha256=source_sha256, staging_root=root / "staging",
    destination_root=root / "published", relative_destination="work/candidate-av1.mp4",
)
index.configure_placement_capacity(
    job.destination_root, capacity_bytes=job.max_output_bytes * 2,
)
index.create_optimization_job(job)
completed = run_optimization_job(
    index, job.job_id, ffmpeg=shutil.which("ffmpeg"), ffprobe=shutil.which("ffprobe"),
    vmaf=vmaf_bin, model=model,
)
if completed.state.value != "published":
    raise SystemExit(f"Durable optimization job ended in {completed.state.value}.")
(root / "optimization-job-id").write_text(completed.job_id)
print(f"optimization_job_id={completed.job_id}")
print(f"optimization_job_state={completed.state.value}")
print(f"optimization_attempts={completed.attempts}")
print(f"optimization_assessment={completed.assessment}")
PY

for item in "$source" "$candidate"; do
    ffprobe -v error -show_streams -show_chapters -show_format -of json "$item" > "$item.probe.json"
done

for pair in "$source:$reference_y4m" "$candidate:$distorted_y4m"; do
    input=${pair%%:*}
    output=${pair#*:}
    ffmpeg -hide_banner -loglevel error -i "$input" -map 0:v:0 \
        -pix_fmt yuv420p -f yuv4mpegpipe -y "$output"
done

"$vmaf_bin" --reference "$reference_y4m" --distorted "$distorted_y4m" \
    --model "path=$model_file" --json --threads 4 --quiet \
    --output "$artifact_dir/vmaf.json"

source_audio_hash=$(ffmpeg -hide_banner -loglevel error -i "$source" \
    -map 0:a:0 -c copy -f hash -hash sha256 - | sed 's/^SHA256=//')
candidate_audio_hash=$(ffmpeg -hide_banner -loglevel error -i "$candidate" \
    -map 0:a:0 -c copy -f hash -hash sha256 - | sed 's/^SHA256=//')

python3 - "$source" "$candidate" "$artifact_dir/vmaf.json" \
    "$source_audio_hash" "$candidate_audio_hash" \
    "$artifact_dir" "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" <<'PY'
import json
from pathlib import Path
import sys

source, candidate, metric_path = map(Path, sys.argv[1:4])
source_audio_hash, candidate_audio_hash = sys.argv[4:6]
artifact_dir = Path(sys.argv[6])
sys.path.insert(0, sys.argv[7])
from controller.media_index import MediaIndex
from controller.media_optimization import MediaSignature, TrackSignature, assess_optimization_candidate

source_probe = json.loads(Path(f"{source}.probe.json").read_text())
candidate_probe = json.loads(Path(f"{candidate}.probe.json").read_text())
metrics = json.loads(metric_path.read_text())

def stream_set(probe):
    return [(row["codec_type"], row["codec_name"]) for row in probe["streams"]]

expected_source_streams = [
    ("video", "h264"), ("audio", "aac"), ("subtitle", "mov_text"), ("data", "bin_data"),
]
expected_output_streams = [
    ("video", "av1"), ("audio", "aac"), ("subtitle", "mov_text"), ("data", "bin_data"),
]
if stream_set(source_probe) != expected_source_streams:
    raise SystemExit("Generated source does not match the declared H.264/AAC/text-subtitle/chapter profile.")
if stream_set(candidate_probe) != expected_output_streams:
    raise SystemExit("Optimization output changed required stream types/codecs.")
for probe in (source_probe, candidate_probe):
    video = next(row for row in probe["streams"] if row["codec_type"] == "video")
    audio = next(row for row in probe["streams"] if row["codec_type"] == "audio")
    if (video.get("width"), video.get("height"), video.get("pix_fmt")) != (1920, 1080, "yuv420p"):
        raise SystemExit("Video geometry or pixel format changed.")
    if (video.get("color_primaries"), video.get("color_transfer"), video.get("color_space")) != (
        "bt709", "bt709", "bt709",
    ):
        raise SystemExit("BT.709 source/target color metadata was not preserved.")
    if (audio.get("sample_rate"), audio.get("channels")) != ("48000", 1):
        raise SystemExit("Required audio format changed.")
if source_probe["chapters"] != candidate_probe["chapters"]:
    raise SystemExit("Chapter metadata changed.")
source_subtitle = next(row for row in source_probe["streams"] if row["codec_type"] == "subtitle")
candidate_subtitle = next(row for row in candidate_probe["streams"] if row["codec_type"] == "subtitle")
if (
    source_subtitle.get("tags", {}).get("language") != "eng"
    or candidate_subtitle.get("tags", {}).get("language") != "eng"
):
    raise SystemExit("Required English subtitle identity was not preserved.")
if source_audio_hash != candidate_audio_hash:
    raise SystemExit("AAC packet stream changed despite the stream-copy profile.")

for path, output in (
    (source, artifact_dir / "source-subtitles.srt"),
    (candidate, artifact_dir / "candidate-subtitles.srt"),
):
    import subprocess
    subprocess.run([
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(path),
        "-map", "0:s:0", "-c:s", "srt", "-f", "srt", "-y", str(output),
    ], check=True)
if (artifact_dir / "source-subtitles.srt").read_text() != (artifact_dir / "candidate-subtitles.srt").read_text():
    raise SystemExit("Subtitle cue text or timing changed during optimization.")

def track_signatures(probe, kind):
    rows = []
    for stream in probe["streams"]:
        if stream["codec_type"] != kind:
            continue
        disposition = stream.get("disposition", {})
        rows.append(TrackSignature(
            codec=stream["codec_name"],
            language=stream.get("tags", {}).get("language", ""),
            role=stream.get("tags", {}).get("title", ""),
            channels=stream.get("channels"),
            sample_rate=int(stream["sample_rate"]) if stream.get("sample_rate") else None,
            forced=bool(disposition.get("forced", 0)),
            hearing_impaired=bool(disposition.get("hearing_impaired", 0)),
        ))
    return tuple(rows)

def chapter_fingerprint(probe):
    encoded = json.dumps(probe["chapters"], sort_keys=True, separators=(",", ":"))
    return encoded

def signature(path, probe):
    video = next(row for row in probe["streams"] if row["codec_type"] == "video")
    return MediaSignature(
        size_bytes=path.stat().st_size,
        video_codec=video["codec_name"],
        width=video["width"], height=video["height"],
        pixel_format=video.get("pix_fmt", ""),
        color_primaries=video.get("color_primaries", ""),
        transfer_characteristics=video.get("color_transfer", ""),
        matrix_coefficients=video.get("color_space", ""),
        color_range=video.get("color_range", ""),
        frame_rate=video.get("avg_frame_rate", ""),
        duration_seconds=float(probe["format"]["duration"]),
        audio_tracks=track_signatures(probe, "audio"),
        subtitle_tracks=track_signatures(probe, "subtitle"),
        chapter_fingerprint=chapter_fingerprint(probe),
    )

mean_vmaf = metrics["pooled_metrics"]["vmaf"]["mean"]
assessment = assess_optimization_candidate(
    signature(source, source_probe), signature(candidate, candidate_probe),
    mean_vmaf=mean_vmaf,
)
if assessment.disposition.value != "accepted":
    raise SystemExit(f"Optimization candidate {assessment.disposition.value}: {', '.join(assessment.reasons)}")
job_id = (artifact_dir / "optimization-job-id").read_text().strip()
index = MediaIndex(artifact_dir / "media-index.sqlite")
job = index.get_optimization_job(job_id)
if job is None or job.state.value != "published":
    raise SystemExit("Durable optimization job did not reach published state.")
if job.assessment != assessment.to_dict() or job.candidate_sha256 is None:
    raise SystemExit("Persisted job evidence does not match the independently probed candidate.")
capacity = index.placement_capacity_usage(job.destination_root)
if capacity is None or capacity["committed_bytes"] != candidate.stat().st_size:
    raise SystemExit("Optimization capacity ledger does not match the published output size.")
source_bytes = source.stat().st_size
candidate_bytes = candidate.stat().st_size
saving = 100 * assessment.size_savings_fraction

print(f"source_bytes={source_bytes}")
print(f"candidate_bytes={candidate_bytes}")
print(f"size_reduction_percent={saving:.2f}")
print(f"mean_vmaf={mean_vmaf:.6f}")
print(f"committed_capacity_bytes={capacity['committed_bytes']}")
print(f"aac_stream_sha256={source_audio_hash}")
print(f"subtitle_tracks={len([row for row in source_probe['streams'] if row['codec_type'] == 'subtitle'])}")
print(f"chapters={len(source_probe['chapters'])} (titles and boundaries preserved)")
PY

printf 'ffmpeg: %s\n' "$(ffmpeg -version | head -n1)"
printf 'VMAF binary revision: %s\n' "$("$vmaf_bin" --version 2>&1 | head -n1)"
printf 'model_sha256: %s\n' "$(sha256sum "$model_file" | cut -d' ' -f1)"
printf 'artifacts: %s\n' "$artifact_dir"
