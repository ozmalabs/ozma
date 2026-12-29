"""Local synthetic benchmark: uv run --no-project --with av==16.1.0 python keyframe.py"""

from fractions import Fraction
import json
import math
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys
from time import perf_counter_ns as clock

import av


W, H, SAMPLES = 1920, 1080, 40
SOURCE = 'testsrc2=size=1920x1080:rate=30:duration=0.4'
REPORT = Path('/tmp/opencode/fa-keyframe.json')


def verify(packets):
    continuous = av.CodecContext.create('h264', 'r')
    continuous.thread_count = 1
    for i, data in enumerate(packets):
        types = [n[0] & 31 for n in re.split(rb'\x00\x00+\x01', data)[1:] if n]
        reference, = continuous.decode(av.Packet(data))
        if i % 3:
            if 1 not in types or 5 in types or reference.key_frame:
                raise ValueError(f'expected inter frame at {i}: {types}')
            continue
        if not (types.index(7) < types.index(8) < types.index(5)) or 1 in types:
            raise ValueError(f'expected SPS/PPS/IDR at {i}: {types}')
        fresh = av.CodecContext.create('h264', 'r')
        fresh.thread_count = 1
        fresh.options = {'err_detect': 'explode'}
        frame, = fresh.decode(av.Packet(data)) + fresh.decode(None)
        if (frame.is_corrupt or not frame.key_frame or (frame.width, frame.height) != (W, H)
                or frame.format.name != 'yuv420p' or reference.is_corrupt):
            raise ValueError(f'invalid isolated decode at {i}')
        for a, b in zip(frame.planes, reference.planes, strict=True):
            if a.line_size == b.line_size == a.width:
                if bytes(a) == bytes(b):
                    continue
            for y in range(a.height):
                if (memoryview(a)[y*a.line_size:y*a.line_size+a.width] !=
                        memoryview(b)[y*b.line_size:y*b.line_size+b.width]):
                    raise ValueError(f'isolated decode differs at {i}')


def open_encoder(codec):
    options = {'forced-idr': '1', 'qp': '24'}
    if codec == 'libx264':
        options.update(preset='ultrafast', tune='zerolatency',
                       **{'x264-params': 'repeat-headers=1:scenecut=0'})
    else:
        options.update(preset='p1', tune='ull', rc='constqp', zerolatency='1',
                       delay='0', **{'rc-lookahead': '0'})
    ctx = av.CodecContext.create(codec, 'w')
    ctx.width, ctx.height, ctx.pix_fmt = W, H, 'yuv420p'
    ctx.time_base, ctx.framerate = Fraction(1, 30), Fraction(30)
    ctx.gop_size, ctx.max_b_frames, ctx.thread_count = 1000, 0, 8
    ctx.options = options.copy()
    ctx.open()
    if ctx.options:
        raise ValueError(f'unused options: {ctx.options}')
    return ctx, options


def measure(codec):
    with av.open(SOURCE, format='lavfi') as source:
        frames = list(source.decode(video=0))
    if len(frames) != 12 or any(f.format.name != 'yuv420p' for f in frames):
        raise ValueError('unexpected synthetic frames')
    start = clock()
    ctx, options = open_encoder(codec)
    opened = clock()
    packets, warm = [], []
    for i in range(3*SAMPLES + 1):
        frame = frames[i % len(frames)]
        frame.pts = i
        frame.time_base = ctx.time_base
        before = clock()
        frame.pict_type = av.video.frame.PictureType.I if i % 3 == 0 else av.video.frame.PictureType.P
        packet, = ctx.encode(frame)
        data = bytes(packet)
        end = clock()
        if packet.pts != i or packet.is_keyframe != (i % 3 == 0):
            raise ValueError(f'unexpected packet at {i}')
        packets.append(data)
        if i == 0:
            first = end
        elif i % 3 == 0:
            warm.append((end-before)/1e6)
    if ctx.encode(None):
        raise ValueError('delayed packets')
    verify(packets)
    return dict(encoder=codec, options=options, setup_ms=(opened-start)/1e6,
                first_after_open_ms=(first-opened)/1e6, cold_total_ms=(first-start)/1e6,
                warm_p50_ms=statistics.median(warm), warm_p95_ms=sorted(warm)[math.ceil(.95*SAMPLES)-1],
                warm_ms=warm, idr_bytes=[len(p) for p in packets[::3]],
                independently_decoded_and_pixel_matched=SAMPLES+1)


def main():
    devices = subprocess.check_output(['nvidia-smi', '--query-gpu=uuid,name,driver_version',
                                       '--format=csv,noheader'], text=True).splitlines()
    rows = []
    for device in ['cpu', *devices[:2]]:
        codec = 'libx264' if device == 'cpu' else 'h264_nvenc'
        env = dict(os.environ, CUDA_VISIBLE_DEVICES=device.split(',')[0])
        output = subprocess.check_output([sys.executable, __file__, codec], env=env, timeout=30)
        rows.append(dict(device=device, **json.loads(output)))
    report = dict(source=SOURCE, pyav=av.__version__, libraries=av.library_versions,
                  format='host yuv420p', gop=1000, b_frames=0, requested_threads=8,
                  pattern='initial IDR then 40 x (P P forced IDR), cyclic 12-frame input',
                  cold='context creation through first packet bytes; excludes imports and source',
                  warm='force through packet bytes, nearest-rank p95; no decode or transport',
                  results=rows)
    REPORT.write_text(json.dumps(report, indent=2) + '\n')
    for row in rows:
        print({k: v for k, v in row.items() if k not in ('warm_ms', 'idr_bytes')})


if __name__ == '__main__':
    if len(sys.argv) == 2:
        print(json.dumps(measure(sys.argv[1])))
    else:
        main()
