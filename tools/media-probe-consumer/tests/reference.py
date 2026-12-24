# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Produce the fixture once and run the checkout's consumer decisions on it."""
import json
from pathlib import Path
import subprocess
import sys
from dataclasses import replace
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


cases = {}


def case(name, want, source=observed, *, video=None, audio=None, container=None):
    if video is not None:
        assert audio is None
        track = VideoFormat(container=container, **video)
        target = Format(MediaType.video, video=track)
    else:
        assert audio is not None
        track = AudioFormat(container=container, **audio)
        target = Format(MediaType.audio, audio=track)
    checks = [accepts(_verify_container, track.container, source),
              accepts(_verify_expected_format, target, source)]
    if all(checks) != want:
        raise AssertionError(f'{name}: executor returned {checks}, wanted {want}')
    cases[name] = {
        'target': target.to_dict(),
        'accepted': all(checks),
        # Unmodified cases run against the independent Rust probe of the file.
        'source': None if source is observed else source.to_dict(),
    }


v = dict(codec='H264', width=96, height=64, bit_depth=8, framerate=10)
a = dict(codec='aac', channels=1, sample_rate=48000, bit_depth=16)
flac = dict(a, codec='FLAC')
case('shared file', True, video=dict(v, hdr=False, pixel_format='yuv420p',
     color_primaries='bt709'), container='MKV')
case('shared audio', True, audio=dict(a, bit_depth=24, lossy=True, language='fra',
     stream_index=2, default=True, bitrate_bps=128000), container='mkv')
case('wrong video container', False, video=v, container='mp4')
case('full video', True, video={k: val for k, val in vars(observed.video).items()
                               if k != 'container'}, container='mkv')
case('near rate', True, video=dict(v, framerate=10.04))
case('far rate', False, video=dict(v, framerate=10.06))
case('expired probe', False, expired, video=dict(v, evidence=observed.video.evidence))
case('absent video', False, replace(observed, video=None), video=v)
case('absent audio', False, replace(observed, audio_tracks=[]), audio=a)
case('default is second', False, audio=flac)
case('wrong container', False, audio=a, container='mp4')
case('absent container', False, replace(observed, container=None), audio=a, container='mkv')
case('literal container', True, audio=a, container='matroska')
for field, value in dict(codec='vp9', width=128, height=72, bit_depth=10,
                         hdr=True, profile='unknown', pixel_format='rgb24').items():
    case(f'video mismatch {field}', False, video={**v, field: value})
for field, value in dict(sample_rate=44100, channels=2, channel_layout='stereo',
                         profile='unknown').items():
    case(f'audio mismatch {field}', False, audio={**a, field: value})

# Controlled observations exercise comparisons without claiming encoder support.
lossless = replace(observed, audio_tracks=observed.audio_tracks[::-1])
case('first flac', True, lossless, audio=flac)
case('flac depth', False, lossless, audio=dict(flac, bit_depth=24))
pcm = replace(lossless, audio_tracks=[replace(lossless.audio_tracks[0], codec='pcm_s16le')])
case('pcm prefix', True, pcm, audio=dict(a, codec='PCM'))
case('pcm depth', False, pcm, audio=dict(a, codec='pcm', bit_depth=24))
hevc = replace(observed, video=replace(observed.video, codec='hevc'))
case('hevc alias', True, hevc, video=dict(v, codec='H265'))
for ext, name in [('mp4', 'MOV'), ('m4v', 'mp4'), ('ts', 'mpegts'), ('ogg', 'OGG')]:
    case(ext, True, replace(observed, container=name), audio=a, container=ext)

hdr = dict(codec='hevc', width=3840, height=2160, framerate=24000/1001,
           profile='Main 10', level=153, bit_depth=10, pixel_format='yuv420p10le',
           color_primaries='bt2020', transfer_characteristics='smpte2084',
           matrix_coefficients='bt2020nc', color_range='tv', chroma_subsampling='4:2:0',
           hdr=True, hdr_format='hdr10', content_light={'max_content': 1000, 'max_average': 400},
           mastering_display={'min_luminance': '1/10000', 'max_luminance': '1000/1'})
proof = replace(observed.video.evidence['codec'], source='synthetic')
uhd = replace(observed, container='mov,mp4,m4a,3gp,3g2,mj2',
              video=VideoFormat(**hdr, evidence=dict.fromkeys(hdr, proof)))
case('HDR10', True, uhd, video=dict(hdr, codec='H265'), container='m4v')
for field, value in dict(level=150, transfer_characteristics='bt709', color_range='pc',
                         matrix_coefficients='bt709', color_primaries='bt709', hdr_format='hlg',
                         chroma_subsampling='4:2:2', content_light={'max_content': 500},
                         mastering_display={'max_luminance': '500/1'}, dolby_vision_profile=8).items():
    case(f'HDR mismatch {field}', False, uhd, video={**hdr, field: value})

for component, field, target in [
    ('video', 'codec', dict(video=v)), ('video', 'bit_depth', dict(video=v)),
    ('video', 'framerate', dict(video=v)), ('video', 'hdr', dict(video=dict(v, hdr=False))),
    ('audio', 'codec', dict(audio=a)), ('audio', 'channels', dict(audio=a)),
    ('audio', 'sample_rate', dict(audio=a)), ('container', 'container', dict(audio=a, container='mkv')),
]:
    track = dict(video=observed.video, audio=observed.audio_tracks[0], container=observed)[component]
    for state in ('missing', 'unknown', 'expired'):
        evidence = track.evidence.copy()
        if state == 'missing':
            del evidence[field]
        elif state == 'unknown':
            evidence[field] = replace(evidence[field], observed_at=None, expires_at=None)
        else:
            now = datetime.now(timezone.utc)
            evidence[field] = replace(evidence[field], observed_at=(now - timedelta(days=2)).isoformat(),
                                      expires_at=(now - timedelta(days=1)).isoformat())
        changed = replace(track, evidence=evidence)
        if component == 'video':
            source = replace(observed, video=changed)
        elif component == 'audio':
            source = replace(observed, audio_tracks=[changed])
        else:
            source = changed
        case(f'{state} {component} {field}', False, source, **target)
        if field == 'framerate':
            case(f'optional rate {state}', True, source, video=dict(v, framerate=0))
        if component == 'container':
            case(f'optional container {state}', True, source, audio=a)


refusals = {}
def refuse(name, target, python_accepts):
    assert accepts(_verify_expected_format, target, observed) == python_accepts, name
    refusals[name] = {'target': target.to_dict(), 'python_accepts': python_accepts}

sub = observed.subtitle_tracks[0]
refuse('subtitle', Format(MediaType.subtitle, subtitle=sub), True)
refuse('empty bundle', Format(MediaType.video, video=VideoFormat(**v), subtitle_tracks=()), False)
refuse('bundle', Format(MediaType.video, video=VideoFormat(**v), subtitle_tracks=(sub,)), True)
refuse('selection', Format(MediaType.video, video=VideoFormat(**v), subtitle_tracks=(sub,),
                           selected_subtitle_stream_index=sub.stream_index), True)
refuse('missing video', Format(MediaType.video), False)
refuse('mixed', Format(MediaType.mixed), False)
refuse('future schema', Format(MediaType.audio, audio=AudioFormat(**a, schema_version=3)), True)

print(json.dumps({
    'scan': {
        'video': [sig.size_bytes, sig.video_codec, sig.width, sig.height, sig.pixel_format],
        'audio': [[a.codec, a.language, a.channels, a.sample_rate] for a in sig.audio_tracks],
        'subtitles': [[s.codec, s.forced, s.hearing_impaired] for s in sig.subtitle_tracks],
    },
    'burn_in': [hls_subtitle_burn_in_support(v, observed.subtitle_tracks[0])[0]
                for v in (observed.video, None)],
    'cases': cases,
    'refusals': refusals,
}))
