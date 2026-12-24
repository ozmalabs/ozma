# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""No-input synthetic subtitle source and independent Python conversion evidence."""
import base64
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from controller.routing.ffmpeg_executor import _build_command, _verify_subtitle_cue_preservation
from controller.routing.formats import Format, MediaType, SubtitleFormat
from controller.routing.probe import probe_local_file


def run(command):
    subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                   check=True, timeout=12)


def capture(root):
    # A synthetic PGS clear-display composition and end segment, no external sample.
    pgs = root / 'image.sup'
    header = b'PG' + bytes(8)
    pgs.write_bytes(header + bytes.fromhex('16 000b 0140 00b4 10 0000 80 00 00 00')
                    + header + bytes.fromhex('80 0000'))
    source = root / 'source.mkv'
    command = ['ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i', 'color=s=320x180:r=12:d=4',
               '-f', 'lavfi', '-i', 'sine=frequency=440:duration=4']
    for lang, first, last in [('eng', 'Good morning', 'Line one\nLine two'),
                              ('fra', 'Bonjour', 'Café à Paris')]:
        path = root / f'{lang}.srt'
        path.write_text(f'1\n00:00:00,250 --> 00:00:01,250\n{first}\n\n'
                        f'2\n00:00:02,500 --> 00:00:03,750\n{last}\n\n', encoding='utf-8')
        command.extend(['-i', str(path)])
    run(command + ['-f', 'sup', '-i', str(pgs), '-map', '0:v', '-map', '1:a', '-map', '2:s',
                   '-map', '3:s', '-map', '4:s', '-c:v', 'libx264', '-threads', '1', '-c:a', 'flac',
                   '-c:s', 'copy', '-c:s:1', 'ass', '-metadata:s:s:0', 'language=eng',
                   '-metadata:s:s:1', 'language=fra', '-metadata:s:s:2', 'language=jpn', str(source)])
    assert 0 < source.stat().st_size <= 1024**2
    target = Format(MediaType.subtitle, subtitle=SubtitleFormat(codec='webvtt', kind='text'))
    tracks = []
    for stream in probe_local_file(source).subtitle_tracks:
        index = stream.stream_index
        entry = dict(index=index, language=stream.language, codec=stream.codec, kind=stream.kind)
        tracks.append(entry)
        if stream.kind != 'text':
            continue
        # The controller's subtitle_convert operation takes one sidecar.
        sidecar = root / f'{index}.{dict(subrip="srt", ass="ass")[stream.codec]}'
        run(['ffmpeg', '-nostdin', '-v', 'error', '-i', str(source), '-map', f'0:{index}',
             '-c:s', 'copy', str(sidecar)])
        vtt = root / f'{index}.vtt'
        run(_build_command('ffmpeg', sidecar, vtt, 'subtitle_convert', target))
        _verify_subtitle_cue_preservation(sidecar, vtt, stream.codec, 'webvtt', 'ffprobe', 10)
        assert 0 < vtt.stat().st_size <= 65536
        entry['vtt'] = vtt.read_bytes().decode('utf-8')
        entry['playlist'] = ('#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n'
                             '#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:4.000,\ncaptions.vtt\n#EXT-X-ENDLIST\n')
    selections = []
    for index, language in [(2, None), (None, 'fra'), (3, 'fra'), (2, 'fra'),
                            (1, None), (None, 'deu'), (4, 'jpn')]:
        matches = [t for t in tracks if (index is None or t['index'] == index)
                   and (language is None or t['language'] == language)]
        selected = matches[0]['index'] if len(matches) == 1 and matches[0]['kind'] == 'text' else None
        selections.append(dict(index=index, language=language, selected=selected))
    return dict(source=base64.b64encode(source.read_bytes()).decode('ascii'),
                tracks=tracks, selections=selections)


if __name__ == '__main__':
    if len(sys.argv) != 1:
        raise SystemExit('no arguments accepted')
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix='ozma-subtitles-') as directory:
        result = capture(Path(directory))
    print(json.dumps(result))
