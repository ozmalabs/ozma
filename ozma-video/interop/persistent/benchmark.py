# SPDX-License-Identifier: AGPL-3.0-only
"""Benchmark persistent software video codecs and export independent OVC1 samples."""
import argparse
from fractions import Fraction
from hashlib import sha256
import json
from pathlib import Path
from statistics import mean, median
import struct
import sys
import zlib

import av

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from hybrid.benchmark import apply, measure, residual


SIDE = 128
HEADER = struct.Struct('>4sBBHQQHHII32s')
CODECS = {
    'avc': (1, 'libx264', 'h264', {
        'preset': 'veryfast', 'tune': 'zerolatency',
        'x264-params': 'repeat-headers=1:annexb=1',
    }),
    'hevc': (2, 'libx265', 'hevc', {
        'preset': 'veryfast', 'tune': 'zerolatency',
        'x265-params': 'repeat-headers=1:annexb=1:pools=none:frame-threads=1:log-level=error',
    }),
    'av1': (3, 'libaom-av1', 'libdav1d', {
        'usage': 'realtime', 'cpu-used': '8', 'lag-in-frames': '0',
    }),
}


def workload(t):
    left, top = (3 * t) % 96, (2 * t) % 96
    pixels = bytearray()
    for y in range(SIDE):
        for x in range(SIDE):
            if left <= x < left + 32 and top <= y < top + 32:
                pixels.extend((235, 50, 28, 192 if x < left + 8 else 255))
            else:
                pixels.extend((2*x, 2*y, x+y, 255))
    return bytes(pixels)


def encoder(name, options):
    ctx = av.CodecContext.create(name, 'w')
    ctx.width = ctx.height = SIDE
    ctx.pix_fmt = 'yuv420p'
    ctx.time_base = Fraction(1, 30)
    ctx.framerate = Fraction(30)
    ctx.gop_size = 120
    ctx.max_b_frames = 0
    ctx.thread_count = 1
    ctx.bit_rate = 0
    ctx.options = dict(options, crf='28')
    ctx.open()
    if ctx.options:
        raise ValueError(f'unused encoder options: {ctx.options}')
    return ctx


def decoder(name):
    ctx = av.CodecContext.create(name, 'r')
    ctx.thread_count = 1
    ctx.open()
    return ctx


def encode(ctx, target, t):
    frame = av.VideoFrame(SIDE, SIDE, 'rgba')
    frame.planes[0].update(target)
    frame = frame.reformat(format='yuv420p')
    frame.pts = t
    packet, = ctx.encode(frame)
    if packet.pts != t or (not t and not packet.is_keyframe):
        raise ValueError('expected immediate packet and initial keyframe')
    return bytes(packet), packet.is_keyframe


def decode(ctx, stream):
    frame, = ctx.decode(av.Packet(stream))
    if frame.is_corrupt or (frame.width, frame.height) != (SIDE, SIDE):
        raise ValueError('invalid decoded frame')
    plane = frame.reformat(format='rgba').planes[0]
    data = bytes(plane)
    return b''.join(data[i:i+SIDE*4] for i in range(0, SIDE*plane.line_size, plane.line_size))


def metrics(target, result):
    if len(target) != len(result):
        raise ValueError('incorrect RGBA length')
    errors = [abs(a-b) for a, b in zip(target, result)]
    return dict(max_abs=max(errors), mae=mean(errors),
                wrong_pixels=sum(any(errors[i:i+4]) for i in range(0, len(errors), 4)))


def row(t, target, result, size, enc, dec, **details):
    return dict(frame=t, payload_bytes=size, encode_ms=enc, decode_ms=dec,
                **metrics(target, result), **details)


def baselines(frames):
    base = bytes((0, 0, 0, 255)) * SIDE**2
    raw, delta = [], []
    for t, target in enumerate(frames):
        data, enc = measure(memoryview(target).tobytes)
        result, dec = measure(memoryview(data).tobytes)
        raw.append(row(t, target, result, len(data), enc, dec))
        data, enc = measure(residual, base, target)
        result, dec = measure(apply, base, data)
        if result != target:
            raise ValueError('OVD1 mismatch')
        delta.append(row(t, target, result, len(data), enc, dec))
        base = result
    return {'raw': raw, 'ovd1': delta}


def export(out, name, stream, reference, target, patch):
    codec, _, dec, _ = CODECS[name]
    if codec != 3 and not stream.startswith((b'\0\0\1', b'\0\0\0\1')):
        raise ValueError('missing Annex B start code')
    header = HEADER.pack(b'OVC1', codec, 0, 0, 1, 1, SIDE, SIDE,
                         len(stream), len(patch), sha256(target).digest())
    fresh = decode(decoder(dec), stream)
    if fresh != reference or apply(fresh, patch) != target:
        raise ValueError('independent round trip failed')
    (out / f'{name}.ovc1').write_bytes(header + stream + patch)
    (out / f'{name}.rgba').write_bytes(reference)
    frame, = decoder(dec).decode(av.Packet(stream))
    if frame.format.name != 'yuv420p':
        raise ValueError('canonical reference requires 8-bit I420')
    y,u,v = [bytes(p) for p in frame.planes]
    sy,su,sv = [p.line_size for p in frame.planes]
    canonical = bytearray()
    for j in range(SIDE):
        for i in range(SIDE):
            c = y[j*sy+i]-16
            d = u[j//2*su+i//2]-128
            e = v[j//2*sv+i//2]-128
            canonical.extend(max(0,min(255,(x+128)>>8)) for x in
                             (298*c+409*e,298*c-100*d-208*e,298*c+516*d))
            canonical.append(255)
    correction = residual(canonical,target)
    # Two ordered messages: verified canonical preview and independently
    # compressed modulo-byte correction bound to that exact base.
    error = max(abs(a-b) for a,b in zip(canonical,target))
    digest = sha256(canonical).digest()
    base = HEADER.pack(b'OVC1',codec,error,1,1,1,SIDE,SIDE,len(stream),0,digest)+stream
    delta = bytes((b-a)&255 for a,b in zip(canonical,target))
    refine = b'OVZ1'+digest+sha256(target).digest()+zlib.compress(delta,3)
    (out / f'{name}.base').write_bytes(base)
    (out / f'{name}.refine').write_bytes(refine)
    header = HEADER.pack(b'OVC1',codec,0,1,1,1,SIDE,SIDE,len(stream),len(correction),sha256(target).digest())
    (out / f'{name}.canonical').write_bytes(header + stream + correction)


def video(out, name, frames):
    _, enc, dec, opts = CODECS[name]
    writer, open_enc = measure(encoder, enc, opts)
    sender, open_local = measure(decoder, dec)
    receiver, open_dec = measure(decoder, dec)
    lossy, exact = [], []
    for t, target in enumerate(frames):
        (stream, key), enc_ms = measure(encode, writer, target, t)
        reference, local_ms = measure(decode, sender, stream)
        patch, diff_ms = measure(residual, reference, target)
        pixels, dec_ms = measure(decode, receiver, stream)
        corrected, apply_ms = measure(apply, pixels, patch)
        if pixels != reference or corrected != target:
            raise ValueError(f'{name} frame {t}: reconstruction mismatch')
        if not t:
            enc_ms += open_enc
            dec_ms += open_dec
            local_ms += open_local
            export(out, name, stream, reference, target, patch)
        lossy.append(row(t, target, pixels, len(stream), enc_ms, dec_ms, keyframe=key))
        exact.append(row(t, target, corrected, len(stream) + len(patch) + HEADER.size,
                         enc_ms + local_ms + diff_ms, dec_ms + apply_ms,
                         local_decode_ms=local_ms, residual_ms=diff_ms, apply_ms=apply_ms,
                         correction_bytes=len(patch)))
    if writer.encode(None) or sender.decode(None) or receiver.decode(None):
        raise ValueError('unexpected buffered output')
    return {name: lossy, name + '+exact': exact}


def summarize(rows):
    warm = rows[1:]
    stats = {k: median(r[k] for r in warm) for k in rows[0] if k.endswith('_ms')}
    for k in ('payload_bytes', 'correction_bytes', 'mae', 'wrong_pixels'):
        if k in rows[0]:
            stats[k] = mean(r[k] for r in warm)
    stats['max_abs'] = max(r['max_abs'] for r in warm)
    return dict(cold=rows[0], warm=stats, total_bytes=sum(r['payload_bytes'] for r in rows))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--out', type=Path, default=Path('/tmp/opencode/ov-persist-run'))
    out = parser.parse_args().out
    out.mkdir(parents=True, exist_ok=True)
    frames = [workload(t) for t in range(31)]
    (out / 'target.rgba').write_bytes(frames[0])
    results = baselines(frames)
    for name in CODECS:
        results.update(video(out, name, frames))
    summary = {name: summarize(rows) for name, rows in results.items()}
    report = dict(pyav=av.__version__, libraries=av.library_versions, side=SIDE,
                  frames=len(frames), summary=summary, samples=results)
    (out / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
    print(json.dumps(summary, indent=2))


if __name__ == '__main__':
    main()
