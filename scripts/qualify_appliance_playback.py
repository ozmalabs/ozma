#!/usr/bin/env python3
"""Generate and exercise only ephemeral synthetic A7 clips; JSON on stdout."""

from dataclasses import asdict
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from controller.appliance_playback import Route, evaluate, fallback
from controller.routing.probe import probe_local_file


CONTROLS = '''
local result = {sync_ms={}}
local phase = 'start'
mp.add_periodic_timer(0.05, function()
    local t = mp.get_property_number('time-pos')
    if not t or mp.get_property_bool('seeking') then return end
    if phase == 'start' and t >= 0.4 then
        result.start = t
        mp.commandv('seek', 2, 'absolute+exact')
        phase = 'seek'
    elseif phase == 'seek' and t >= 1.9 then
        mp.set_property_bool('pause', true)
        result.seek = t
        phase = 'hold'
        mp.add_timeout(0.3, function()
            result.held = mp.get_property_number('time-pos')
            mp.set_property_bool('pause', false)
            phase = 'resume'
        end)
    elseif phase == 'resume' then
        local sync = mp.get_property_number('avsync')
        if sync then table.insert(result.sync_ms, math.abs(sync)*1000) end
        if t >= 3.2 then
            result.resumed = t
            result.video = mp.get_property('video-out-params/pixelformat')
            result.audio = mp.get_property('audio-out-params/samplerate')
            result.subtitle = mp.get_property('sub-text')
            print('A7:' .. require('mp.utils').format_json(result))
            mp.commandv('quit')
        end
    end
end)
'''


def run(*args):
    return subprocess.check_output(args, text=True, timeout=30, stdin=subprocess.DEVNULL)


def generate(root):
    cue = root / 'cue.srt'
    cue.write_text('1\n00:00:01,000 --> 00:00:03,900\nA7 marker\n')
    ffmpeg = ['ffmpeg', '-v', 'error', '-filter_threads', '1']
    sdr = ['-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-color_primaries', 'bt709',
           '-colorspace', 'bt709', '-color_trc', 'bt709']
    hdr = ['-c:v', 'libx265', '-pix_fmt', 'yuv420p10le', '-x265-params',
           'pools=none:frame-threads=1:log-level=error:colorprim=bt2020:transfer=smpte2084:'
           'colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)'
           'WP(15635,16450)L(10000000,1):max-cll=1000,400']
    for name, options in [('sdr', sdr), ('hdr10', hdr)]:
        run(*ffmpeg, '-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=25:duration=4',
            '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000:duration=4',
            '-i', cue, *options, '-preset', 'ultrafast', '-c:a', 'aac', '-c:s', 'mov_text',
            root / f'{name}.mp4')
    run(*ffmpeg, '-i', root / 'hdr10.mp4', '-map', '0', '-vf',
        'zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable,'
        'zscale=t=bt709:m=bt709:r=tv,format=yuv420p', *sdr, '-c:a', 'copy', '-c:s', 'copy',
        root / 'mapped.mp4')


def measure(path, script, hdr):
    media = probe_local_file(path, ffprobe='ffprobe')
    v = media.video
    audio = [(a.codec, a.sample_rate) for a in media.audio_tracks]
    subs = [s.codec for s in media.subtitle_tracks]
    expected = ('hevc', 10, 'smpte2084', 'bt2020', 'hdr10') if hdr else (
        'h264', 8, 'bt709', 'bt709', None)
    if ((v.codec, v.bit_depth, v.transfer_characteristics, v.color_primaries, v.hdr_format) != expected
            or audio != [('aac', 48000)] or subs != ['mov_text']):
        raise ValueError(f'unexpected tracks: {v.codec}, {v.hdr_format}, {audio}, {subs}')
    log = run('mpv', '--no-config', '--load-scripts=no', '--vo=null', '--ao=null',
              '--hwdec=no', '--sid=1', '--no-input-terminal', '--quiet',
              '--no-osc', '--no-ytdl', '--script=' + str(script), path)
    trace = json.loads(next(line.split('A7:', 1)[1] for line in log.splitlines() if 'A7:' in line))
    samples = trace.pop('sync_ms')
    if not (trace['start'] < 1.5 and abs(trace['seek'] - 2) <= .08
            and trace['held'] == trace['seek'] and trace['resumed'] >= 3.2
            and trace['video'] and trace['audio'] == '48000' and trace['subtitle'] == 'A7 marker'
            and len(samples) >= 10 and max(samples) <= 100):
        raise ValueError(f'failed controls/output: {trace}, {samples}')
    return dict(sha256=hashlib.sha256(path.read_bytes()).hexdigest(), container=media.container,
                codec=v.codec, profile=v.profile, transfer=v.transfer_characteristics,
                primaries=v.color_primaries, hdr=v.hdr_format, audio=audio, subtitles=subs,
                mpv_null=trace, sync_samples=len(samples), max_abs_avsync_ms=round(max(samples), 3))


def qualify(root):
    script = root / 'controls.lua'
    script.write_text(CONTROLS)
    generate(root)
    clips = {name: measure(root / f'{name}.mp4', script, name == 'hdr10')
             for name in ('sdr', 'hdr10', 'mapped')}
    rows = []
    for receiver in ('mpv-null', 'native-media', 'browser', 'hdmi'):
        for source, transform, output in [('sdr', 'direct', 'sdr'), ('hdr10', 'direct', 'hdr10'),
                                          ('hdr10', 'tone-map', 'mapped'), ('dv5', 'direct', None),
                                          ('dv5', 'apply-rpu', None)]:
            route = Route(source, source, receiver, transform)
            measured = receiver == 'mpv-null' and output is not None
            rows.append(dict(**asdict(route), expected=route.expected, scope=route.scope,
                             rendition=output, receiver_output=None, independent_panel=None,
                             observation=output if measured else None,
                             status='fixture' if measured else 'blocked',
                             residual='DV5 unavailable' if not output else
                             'null sinks only' if measured else 'target and joined gates pending'))
    policy = dict(approved={'direct', 'tone-map'}, supported={'sdr'})
    request = Route('hdr10', 'hdr10', 'mpv-null')
    mapped = Route('hdr10', 'hdr10', 'mpv-null', 'tone-map')
    if evaluate(request, **policy) != 'rejected' or fallback(request, [mapped], **policy) != mapped:
        raise ValueError('invalid fixture fallback')
    return dict(parent='A7 P4/S3', versions=[run(tool, '-version' if tool != 'mpv' else '--version')
                .splitlines()[0] for tool in ('ffmpeg', 'ffprobe', 'mpv')], clips=clips, routes=rows,
                sdr_only_fixture='direct HDR10 rejected; offer mapped to same viewer and sink',
                standalone_passes=[])


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='a7-') as directory:
        print(json.dumps(qualify(Path(directory)), indent=2))
