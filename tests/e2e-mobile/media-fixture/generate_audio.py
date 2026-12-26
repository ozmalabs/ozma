#!/usr/bin/env python3
"""Run after generate_timing.py in the media-fixture directory."""

import json
import subprocess
import tempfile
from pathlib import Path


SOURCE = Path('src/main/assets/ozma-timing.mp4')
OUTPUT = SOURCE.with_name('ozma-audio.mp4')


def main():
    if not SOURCE.is_file():
        raise SystemExit('Run python3 -B generate_timing.py first')
    with tempfile.TemporaryDirectory(dir=OUTPUT.parent) as scratch:
        target = Path(scratch) / OUTPUT.name
        # Keep the AVC timing markers; replace the silent track with two test tones.
        subprocess.run([
            'ffmpeg', '-nostdin', '-v', 'error', '-i', str(SOURCE),
            '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000:duration=12',
            '-f', 'lavfi', '-i', 'sine=frequency=880:sample_rate=48000:duration=12',
            '-map', '0:v:0', '-map', '1:a:0', '-map', '2:a:0', '-c:v', 'copy',
            '-c:a', 'aac', '-threads:a', '1', '-ac', '1', '-b:a', '96k',
            '-metadata:s:a:0', 'language=eng', '-disposition:a:0', 'default',
            '-metadata:s:a:1', 'language=fra', '-disposition:a:1', '0',
            '-movflags', '+faststart', str(target),
        ], check=True, timeout=60)
        video, english, french = json.loads(subprocess.check_output([
            'ffprobe', '-v', 'error', '-show_streams', '-of', 'json', str(target),
        ], timeout=15))['streams']
        if video['codec_name'] != 'h264' or float(video['duration']) != 12:
            raise RuntimeError('Expected the 12-second AVC timing control')
        for track, language, default in ((english, 'eng', 1), (french, 'fra', 0)):
            if (track['codec_name'] != 'aac' or track['channels'] != 1
                    or track['sample_rate'] != '48000' or float(track['duration']) != 12
                    or track['tags']['language'] != language or track['disposition']['default'] != default):
                raise RuntimeError(f'Unexpected {language} audio track')
        target.replace(OUTPUT)
    print(OUTPUT)


if __name__ == '__main__':
    main()
