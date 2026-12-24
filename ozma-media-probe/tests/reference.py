# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Run via qualification.rs from the checkout root; emit one reference dict."""
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import sys

from controller.routing.ffmpeg_provider import discover_ffmpeg_build
from controller.routing.probe import probe_local_file, run_bounded_output


def presentation(case, root):
    subtitle = root / "synthetic.srt"
    subtitle.write_text(
        "1\n00:00:00,000 --> 00:00:00,500\nSynthetic subtitle fixture\n",
        encoding="utf-8",
    )
    media = root / f"{case}.mkv"
    # M0 capture recipe, optionally mapping the synthetic tracks twice.
    args = [
        "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=size=64x36:rate=2:duration=1",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=1",
        "-i", str(subtitle), "-map", "0:v:0", "-map", "1:a:0", "-map", "2:s:0",
        "-shortest", "-c:v", "libx264", "-threads", "1", "-preset", "ultrafast",
        "-pix_fmt", "yuv420p", "-c:a:0", "aac", "-metadata:s:a:0", "language=eng",
        "-c:s", "srt", "-metadata:s:s:0", "language=eng", "-disposition:s:0", "forced",
    ]
    if case == "extra":
        args.extend([
            "-map", "1:a:0", "-map", "2:s:0", "-c:a:1", "flac",
            "-metadata:s:a:1", "language=fra", "-disposition:a:1", "default",
            "-metadata:s:s:1", "language=fra", "-disposition:s:1", "hearing_impaired",
        ])
    run_bounded_output([*args, str(media)], timeout_seconds=15)
    return probe_local_file(
        media, ffprobe="ffprobe", now=datetime(2026, 12, 15, tzinfo=timezone.utc),
        evidence_ttl=timedelta(hours=24),
    )


if __name__ == "__main__":
    case, directory = sys.argv[1:]
    if case == "inventory":
        result = discover_ffmpeg_build("ffmpeg", "ffprobe")
    else:
        result = presentation(case, Path(directory))
    print(json.dumps(result.to_dict()))
