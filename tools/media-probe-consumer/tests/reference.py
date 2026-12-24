# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Produce the fixture once and run the checkout's consumer decisions on it."""
import json
from pathlib import Path
import subprocess
import sys
from datetime import datetime, timedelta, timezone

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from controller.media_hls import hls_subtitle_burn_in_support
from controller.media_optimization_worker import _probe, _signature
from controller.routing.ffmpeg_executor import (
    FfmpegExecutionError, _verify_container, _verify_expected_format,
)
from controller.routing.formats import AudioFormat, Format, VideoFormat
from controller.routing.model import MediaType
from controller.routing.probe import probe_local_file


def accepts(check, *args):
    try:
        check(*args)
    except FfmpegExecutionError:
        return False
    return True


path = Path(sys.argv[1])
cue = path.with_suffix('.srt')
cue.write_text('1\n00:00:00,000 --> 00:00:00,400\nTest\n', encoding='utf-8')
subprocess.run([
    'ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i',
    'color=size=96x64:rate=10:duration=0.5', '-f', 'lavfi', '-i',
    'sine=sample_rate=48000:duration=0.5', '-i', str(cue),
    '-map', '0:v', '-map', '1:a', '-map', '1:a', '-map', '2:s',
    '-c:v', 'libx264', '-threads:v', '1', '-color_trc', 'bt709',
    '-colorspace', 'bt709', '-color_primaries', 'bt709', '-color_range', 'tv',
    '-c:a:0', 'aac', '-c:a:1', 'flac', '-disposition:a:0', '0',
    '-disposition:a:1', 'default', '-metadata:s:a:0', 'language=eng',
    '-metadata:s:a:1', 'language=fra', '-c:s', 'srt', '-disposition:s', 'forced',
    str(path),
], check=True, timeout=20)
sig = _signature(path, _probe('ffprobe', path))
observed = probe_local_file(path)
expired = probe_local_file(path, now=datetime.now(timezone.utc) - timedelta(days=2))


def video(rate, source=observed):
    target = VideoFormat(codec='h264', width=96, height=64, framerate=rate)
    return accepts(_verify_expected_format, Format(MediaType.video, video=target), source)


def audio(codec):
    target = AudioFormat(codec=codec, channels=1, sample_rate=48000)
    return accepts(_verify_expected_format, Format(MediaType.audio, audio=target), observed)


print(json.dumps({
    'scan': {
        'video': [sig.size_bytes, sig.video_codec, sig.width, sig.height, sig.pixel_format],
        'audio': [[a.codec, a.language, a.channels, a.sample_rate] for a in sig.audio_tracks],
        'subtitles': [[s.codec, s.forced, s.hearing_impaired] for s in sig.subtitle_tracks],
    },
    'burn_in': [hls_subtitle_burn_in_support(v, observed.subtitle_tracks[0])[0]
                for v in (observed.video, None)],
    'container': [accepts(_verify_container, ext, observed) for ext in ('mkv', 'mp4')],
    'video': [video(10.04), video(10.06), video(10, expired)],
    'audio': [audio('aac'), audio('flac')],
}))
