# SPDX-License-Identifier: AGPL-3.0-only
"""Compare native and persistent software codecs on identical packed RGBA8."""
from fractions import Fraction
from hashlib import sha256
import json
from pathlib import Path
import platform
from statistics import mean, median
import subprocess
import sys
import tempfile
from time import perf_counter_ns

import av

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from persistent.benchmark import CODECS, decoder

W, H = 1920, 1080
N = 8
SCENES = ('desktop', 'conference', 'broadcast')
NATIVE = '/tmp/opencode/ovnative/release/examples/ov_workloads'


def encoder(name, options):
    ctx = av.CodecContext.create(name, 'w')
    ctx.width, ctx.height = W, H
    ctx.pix_fmt = 'yuv420p'
    ctx.time_base, ctx.framerate = Fraction(1, 30), Fraction(30)
    ctx.gop_size, ctx.max_b_frames = 120, 0
    ctx.thread_count, ctx.bit_rate = 1, 0
    ctx.options = dict(options, crf='28')
    ctx.open()
    if ctx.options:
        raise ValueError(f'unused options: {ctx.options}')
    return ctx


def peer(directory, scene, codec, hashes):
    _, enc, dec, options = CODECS[codec]
    rows, outputs = [], []
    for t in range(N):
        rgba = (directory / f'{scene}-{t}.rgba').read_bytes()
        digest = sha256(rgba).hexdigest()
        if digest != hashes[scene, t]:
            raise ValueError('fixture changed')
        start = perf_counter_ns()
        if t == 0:
            writer = encoder(enc, options)
        frame = av.VideoFrame(W, H, 'rgba')
        frame.planes[0].update(rgba)
        yuv = frame.reformat(format='yuv420p')
        yuv.pts = t
        ready = perf_counter_ns()
        packet, = writer.encode(yuv)
        payload = bytes(packet)
        sent = perf_counter_ns()
        if t == 0:
            reader = decoder(dec)
        decoded, = reader.decode(av.Packet(payload))
        received = perf_counter_ns()
        plane = decoded.reformat(format='rgba').planes[0]
        output = bytes(plane)
        if plane.line_size != W * 4:
            output = b''.join(output[i:i+W*4] for i in range(0, H*plane.line_size, plane.line_size))
        end = perf_counter_ns()
        if packet.pts != t or (not t and not packet.is_keyframe):
            raise ValueError('unexpected frame order or missing keyframe')
        if decoded.is_corrupt or (decoded.width, decoded.height) != (W, H) or len(output) != W*H*4:
            raise ValueError('invalid output')
        outputs.append(output)
        rows.append(dict(scene=scene, codec=codec, frame=t, sha256=digest,
                         payload_bytes=len(payload), keyframe=packet.is_keyframe,
                         encode_ms=(sent-start)/1e6, decode_ms=(end-sent)/1e6,
                         setup_and_input_ms=(ready-start)/1e6, output_ms=(end-received)/1e6))
    if writer.encode(None) or reader.decode(None):
        raise ValueError('delayed frames')
    checks = subprocess.check_output([NATIVE, directory, scene], input=b''.join(outputs))
    for row, check in zip(rows, checks.splitlines(), strict=True):
        row.update(json.loads(check))
    return rows


def summary(rows):
    result = []
    for scene in SCENES:
        for codec in ('tiled', 'temporal', *CODECS):
            run = [r for r in rows if (r['scene'], r['codec']) == (scene, codec)]
            if [r['frame'] for r in run] != list(range(N)):
                raise ValueError('incomplete run')
            for phase, group in [('cold', run[:1]), ('warm', run[1:])]:
                psnr = [r['rgb_psnr_db'] for r in group if not r['exact']]
                result.append(dict(scene=scene, codec=codec, phase=phase, frames=len(group),
                                   exact_frames=sum(r['exact'] for r in group),
                                   mean_bytes=mean(r['payload_bytes'] for r in group),
                                   median_encode_ms=median(r['encode_ms'] for r in group),
                                   median_decode_ms=median(r['decode_ms'] for r in group),
                                   mean_rgb_mae=mean(r['rgb_mae'] for r in group),
                                   mean_finite_rgb_psnr_db=mean(psnr) if psnr else None))
    return result


def main():
    with tempfile.TemporaryDirectory(dir='/tmp/opencode') as tmp:
        rows = list(map(json.loads, subprocess.check_output([NATIVE, tmp]).splitlines()))
        hashes = {(r['scene'], r['frame']): r['sha256'] for r in rows}
        for scene in SCENES:
            for codec in CODECS:
                rows.extend(peer(Path(tmp), scene, codec, hashes))
    report = dict(width=W, height=H, pixel_format='opaque RGBA8', frames_per_scene=N,
                  platform=platform.platform(), python=platform.python_version(),
                  pyav=av.__version__, libraries=av.library_versions, codecs=CODECS,
                  peer_settings=dict(crf=28, threads=1, fps=30, gop=120, pix_fmt='yuv420p'),
                  boundaries='CPU wall time; first frame includes setup; copies and conversion included; '
                  'payload only (tiled includes ID, temporal starts raw); no I/O, metrics, network, '
                  'presentation or teardown. Null PSNR means exact. See workloads/README.md.',
                  summary=summary(rows), rows=rows)
    Path('/tmp/opencode/ov-workloads-results.json').write_text(json.dumps(report, indent=2, allow_nan=False)+'\n')


if __name__ == '__main__':
    main()
