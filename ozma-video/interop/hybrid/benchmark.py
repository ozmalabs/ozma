# SPDX-License-Identifier: AGPL-3.0-only
"""Local, fixed-tile RGBA8 codec and residual benchmark. See README.md."""
import argparse
import json
import random
import socket
import subprocess
from time import perf_counter_ns


SIDE = 64
SIZE = SIDE * SIDE * 4
CODECS = {
    'avc': ('h264', 'libx264', '-preset veryfast'),
    'hevc': ('hevc', 'libx265', '-preset veryfast -x265-params pools=none:frame-threads=1'),
    'av1': ('ivf', 'libaom-av1', '-cpu-used 8 -b:v 0'),
}


def tag(data):
    h = 0xcbf29ce484222325
    for b in data:
        h = ((h ^ b) * 0x100000001b3) & 0xffffffffffffffff
    return h.to_bytes(8, 'little')


def residual(base, target, bound=0):
    if len(base) != len(target):
        raise ValueError('reference length')
    edits = bytearray()
    start = 0
    for i, (a, b) in enumerate(zip(base, target)):
        if abs(a - b) <= bound:
            continue
        gap = i - start
        while gap >= 128:
            edits.append(128 | (gap & 127))
            gap >>= 7
        edits.extend((gap, (b - a) & 255))
        start = i + 1
    if not edits:
        return b''
    body = b'OVD1' + tag(base) + edits
    return body + tag(body)


def apply(base, packet):
    if not packet:
        return base
    if (not 22 <= len(packet) <= 20 + 2 * len(base) or packet[:4] != b'OVD1'
            or packet[4:12] != tag(base) or packet[-8:] != tag(packet[:-8])):
        raise ValueError('invalid OVD1 or mismatched reference')
    out = bytearray(base)
    edits = iter(packet[12:-8])
    pos = 0
    try:
        for b in edits:
            shift = 0
            while b >= 128:
                pos += (b & 127) << shift
                shift += 7
                if shift > 28:
                    raise ValueError('gap overflow')
                b = next(edits)
            pos += b << shift
            out[pos] = (out[pos] + next(edits)) & 255
            pos += 1
    except (IndexError, StopIteration) as exc:
        raise ValueError('invalid edit') from exc
    return bytes(out)


def ffmpeg(codec, data, encode):
    fmt, encoder, options = CODECS[codec]
    raw = f'-f rawvideo -pix_fmt rgba -s {SIDE}x{SIDE}'
    source = raw if encode else f'-f {fmt}'
    dest = (f'-c:v {encoder} -pix_fmt yuv420p -crf 28 {options} -f {fmt}'
            if encode else '-pix_fmt rgba -f rawvideo')
    cmd = (f'ffmpeg -nostdin -v error -filter_threads 1 -threads 1 {source} '
           f'-i pipe:0 -frames:v 1 -threads 1 {dest} pipe:1')
    p = subprocess.run(cmd.split(), input=data, capture_output=True, timeout=30)
    if p.returncode or not p.stdout or (not encode and len(p.stdout) != SIZE):
        raise RuntimeError(f'{codec}: {p.stderr.decode(errors="replace")}')
    return p.stdout


def tiles():
    black = bytes([0, 0, 0, 255]) * SIDE**2
    sparse = bytearray(black)
    sparse[4:8] = sparse[-4:] = b'\xff' * 4
    yield 'sparse', black, bytes(sparse)
    ramp = bytearray()
    for y in range(SIDE):
        for x in range(SIDE):
            ramp.extend([2 * (x + y)] * 3 + [255])
    yield 'ramp', black, bytes(ramp)
    ramp[0:4] = bytes([255, 0, 0, 255])
    yield 'accent', black, bytes(ramp)
    rng = random.Random(42)
    yield 'noise', black, bytes(rng.randrange(256) for _ in range(SIZE))


def measure(fn, *args):
    start = perf_counter_ns()
    value = fn(*args)
    return value, (perf_counter_ns() - start) / 1e6


def region(sock, name, base, target, bound):
    rows = []

    def trial(mode, payload, encode_ms, decoder, limit, correction_bytes=0):
        sock.send(payload)
        wire = sock.recv(65535)
        if wire != payload:
            raise RuntimeError('loopback mismatch')
        pixels, decode_ms = measure(decoder, wire)
        if len(pixels) != SIZE:
            raise ValueError('incorrect tile length')
        errors = [abs(a - b) for a, b in zip(target, pixels)]
        peak = max(errors)
        if peak > limit:
            raise ValueError(f'{mode} exceeds promised bound: {peak} > {limit}')
        rows.append(dict(mode=mode, payload_bytes=len(wire), correction_bytes=correction_bytes,
                         encode_ms=encode_ms, decode_ms=decode_ms, max_abs=peak,
                         mae=sum(errors) / SIZE,
                         wrong_pixels=sum(any(errors[i:i+4]) for i in range(0, SIZE, 4))))

    payload, ms = measure(memoryview(target).tobytes)
    trial('replace', payload, ms, bytearray, 0)
    payload, ms = measure(residual, base, target)
    trial('ovd1', payload, ms, lambda p: apply(base, p), 0)
    for codec in CODECS:
        stream, enc_ms = measure(ffmpeg, codec, target, True)
        trial(codec, stream, enc_ms, lambda p: ffmpeg(codec, p, False), 255)
        reference, local_ms = measure(ffmpeg, codec, stream, False)

        def decode_corrected(packet):
            split = 4 + int.from_bytes(packet[:4], 'big')
            return apply(ffmpeg(codec, packet[4:split], False), packet[split:])

        for label, limit in [('exact', 0), ('bounded', bound)]:
            sidecar, ms = measure(residual, reference, target, limit)
            packet = len(stream).to_bytes(4, 'big') + stream + sidecar
            trial(f'{codec}+{label}', packet, enc_ms + local_ms + ms,
                  decode_corrected, limit, len(sidecar))

    def choose(limit):
        eligible = (r for r in rows if r['max_abs'] <= limit)
        return min(eligible, key=lambda r: r['payload_bytes'])['mode']

    return dict(region=name, exact=choose(0), bounded=choose(bound), candidates=rows)


def run(bound):
    if not 1 <= bound <= 255:
        raise ValueError('bound must be 1..255')
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(('127.0.0.1', 0))
        sock.connect(sock.getsockname())
        sock.settimeout(2)
        return dict(side=SIDE, max_abs_rgba=bound,
                    regions=[region(sock, *tile, bound) for tile in tiles()])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bound', type=int, default=8, help='maximum RGBA channel error (1..255)')
    print(json.dumps(run(parser.parse_args().bound), indent=2))
