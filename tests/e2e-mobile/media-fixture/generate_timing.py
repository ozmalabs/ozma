#!/usr/bin/env python3
"""Generate the Android timing control from the media-fixture working directory."""

import json
import subprocess
import tempfile
from pathlib import Path


OUTPUT = Path('src/main/assets/ozma-timing.mp4')
WIDTH, HEIGHT, FPS, SECONDS = 640, 360, 10, 12
# Three-bit rows of the five-row frame counter, 000 through 119.
DIGITS = ('75557', '26227', '71747', '71717', '55711',
          '74717', '74757', '71111', '75757', '75717')


def frame(number):
    # Limited-range BT.709 Y', Cb, Cr for red, green and blue. Extend each
    # color beyond the center half so that no marker touches the sample area.
    y, cb, cr = ((63, 102, 240), (173, 42, 26), (32, 240, 118))[number // (4 * FPS)]
    banner = WIDTH * 80
    size = WIDTH * HEIGHT
    luma = bytearray([16]) * banner + bytearray([y]) * (size - banner)
    for digit, char in enumerate(f'{number:03d}'):
        for row, bits in enumerate(DIGITS[int(char)]):
            for col in range(3):
                if int(bits) & (4 >> col):
                    x = 16 + digit * 48 + col * 12
                    for line in range(10 + row * 12, 22 + row * 12):
                        start = line * WIDTH + x
                        luma[start:start + 12] = bytes([235]) * 12
    neutral = bytes([128]) * (banner // 4)
    return bytes(luma) + b''.join(neutral + bytes([c]) * ((size - banner) // 4)
                                 for c in (cb, cr))


def main():
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=OUTPUT.parent) as scratch:
        target = Path(scratch) / OUTPUT.name
        subprocess.run([
            'ffmpeg', '-nostdin', '-v', 'error', '-f', 'rawvideo', '-pix_fmt', 'yuv420p',
            '-s', f'{WIDTH}x{HEIGHT}', '-framerate', str(FPS), '-i', 'pipe:0',
            '-f', 'lavfi', '-i', f'anullsrc=r=48000:cl=mono:d={SECONDS}',
            '-map', '0:v:0', '-map', '1:a:0', '-c:v', 'libx264', '-threads:v', '2',
            '-profile:v', 'baseline', '-pix_fmt', 'yuv420p', '-g', str(FPS),
            '-sc_threshold', '0', '-bf', '0', '-color_range', 'tv', '-colorspace', 'bt709',
            '-color_trc', 'bt709', '-color_primaries', 'bt709', '-c:a', 'aac',
            '-threads:a', '1', '-t', str(SECONDS), '-movflags', '+faststart', str(target),
        ], input=b''.join(frame(n) for n in range(SECONDS * FPS)), check=True, timeout=60)
        info = json.loads(subprocess.check_output([
            'ffprobe', '-v', 'error', '-show_streams', '-of', 'json', str(target),
        ], timeout=15))
        video, audio = info['streams']
        if (video['codec_name'] != 'h264' or 'Baseline' not in video['profile']
                or video['pix_fmt'] != 'yuv420p' or video['color_range'] != 'tv'
                or any(video[k] != 'bt709' for k in ('color_space', 'color_transfer', 'color_primaries'))
                or int(video['nb_frames']) != SECONDS * FPS or audio['codec_name'] != 'aac'
                or any(float(stream['duration']) != SECONDS for stream in (video, audio))):
            raise RuntimeError('Unexpected timing asset format')
        target.replace(OUTPUT)
    print(OUTPUT)


if __name__ == '__main__':
    main()
