"""Local BF/BI regional playback and sharing experiment. See README.md."""

import json
import math
import struct
import zlib
from collections import Counter
from dataclasses import dataclass
from fractions import Fraction
from pathlib import Path
from time import perf_counter

import av


W, H, N = 128, 96, 6
CODECS = {
    'avc': ('libx264', 'h264', {'preset': 'veryfast'}),
    'hevc': ('libx265', 'hevc', {'preset': 'fast', 'x265-params': 'pools=none:log-level=error'}),
    'av1': ('libaom-av1', 'libdav1d', {'usage': 'realtime', 'cpu-used': '8'}),
}
OPTIONS = [('exact', 0)] + [(name, crf) for name in CODECS for crf in (24, 46)]
LIMITS = dict(viewers=4, entries=28, cache_bytes=512*1024, encodes=28, viewer_bytes=65536)
RECT = struct.Struct('!BBBB')
LENGTH = struct.Struct('!I')


def check(ok, message):
    if not ok:
        raise AssertionError(message)


def source(t, ui):
    if ui:
        data = bytearray([230]) * (W*H)
        for y in range(8, H-8, 12):
            data[y*W+8:y*W+100] = bytes([30])*92
        x = 3*t % (W-6)
        for y in range(34, 46):
            data[y*W+x:y*W+x+5] = bytes([16])*5
        return bytes(data)
    return bytes(16 + ((x+2*t)*3 + y*2 + ((x+2*t)*y//31)) % 215
                 for y in range(H) for x in range(W))


def patches(frames):
    prev = None
    for frame in frames:
        x, y, w, h = 0, 0, W, H
        if prev is not None:
            diff = [i for i, (a, b) in enumerate(zip(prev, frame)) if a != b]
            if not diff:
                yield RECT.pack(0, 0, 0, 0)
                continue
            x = min(i % W for i in diff)
            y = diff[0] // W
            w = max(i % W for i in diff) - x + 1
            h = diff[-1] // W - y + 1
        data = b''.join(frame[j*W+x:j*W+x+w] for j in range(y, y+h))
        yield RECT.pack(x, y, w, h) + zlib.compress(data)
        prev = frame


def encode(frames, name, crf):
    if name == 'exact':
        return tuple(patches(frames))
    encoder, _, options = CODECS[name]
    ctx = av.CodecContext.create(encoder, 'w')
    ctx.width, ctx.height, ctx.pix_fmt = W, H, 'yuv420p'
    ctx.thread_count, ctx.bit_rate = 1, 0
    ctx.time_base = Fraction(1, 30)
    ctx.options = dict(options, crf=str(crf))
    packets = []
    for i, data in enumerate(frames):
        frame = av.VideoFrame(W, H, 'yuv420p')
        frame.pts = i
        frame.planes[0].update(data)
        for plane in frame.planes[1:]:
            plane.update(bytes([128]) * plane.buffer_size)
        packets.extend(ctx.encode(frame))
    packets.extend(ctx.encode(None))
    check(packets[0].is_keyframe and not ctx.options, (name, ctx.options))
    return tuple(map(bytes, packets))


def decode(name, packets):
    if name == 'exact':
        canvas = bytearray(W*H)
        for p in packets:
            x, y, w, h = RECT.unpack_from(p)
            check(x+w <= W and y+h <= H, 'rectangle bounds')
            data = zlib.decompress(p[4:]) if w else b''
            check(len(data) == w*h, 'patch length')
            for row in range(h):
                start = (y+row)*W+x
                canvas[start:start+w] = data[row*w:(row+1)*w]
            yield bytes(canvas)
        return
    ctx = av.CodecContext.create(CODECS[name][1], 'r')
    ctx.thread_count = 1
    for packet in [av.Packet(p) for p in packets] + [None]:
        for f in ctx.decode(packet):
            check((f.width, f.height) == (W, H), 'decoded dimensions')
            plane = f.planes[0]
            raw, stride = bytes(plane), plane.line_size
            yield b''.join(raw[i*stride:i*stride+W] for i in range(H))


def quality(ref, actual):
    check(len(actual) == len(ref) == N, 'frame count')
    errors = [sum((x-y)**2 for x, y in zip(a, b, strict=True)) for a, b in zip(ref, actual)]
    worst = max(errors)
    return 10*math.log10(255**2*len(ref[0])/worst) if worst else math.inf


def display(db):
    return 'exact' if math.isinf(db) else round(db, 3)


@dataclass(frozen=True)
class Output:
    packets: tuple
    size: int
    db: float
    encode_ms: float


class Pool:
    def __init__(self, **limits):
        self.limits = LIMITS | limits
        self.grants = {}
        self.stats = Counter()
        self.reset()

    def reset(self):
        self.outputs = {}
        self.pending = {}
        self.used = Counter()
        self.jobs = self.size = 0

    def grant(self, viewer, scope, codecs, floor):
        if len(self.grants) >= self.limits['viewers']:
            raise BufferError('viewers')
        self.grants[viewer] = (scope, codecs, floor, object())

    def revoke(self, viewer):
        scope = self.grants.pop(viewer)[0]
        self.pending.pop(viewer, None)
        if not any(g[0] == scope for g in self.grants.values()):
            for key in list(self.outputs):
                if key[0] == scope:
                    self.size -= self.outputs.pop(key).size

    def plan(self, viewer, group, tile, frames, ui):
        scope, codecs, floor, generation = self.grants[viewer]
        choices = []
        for name, crf in OPTIONS:
            if name not in codecs:
                continue
            key = scope, group, tile, name, crf
            if key in self.outputs:
                self.stats['candidate_hits'] += 1
            else:
                if self.jobs >= self.limits['encodes'] or len(self.outputs) >= self.limits['entries']:
                    raise BufferError('work or entries')
                self.jobs += 1
                self.stats['encodes'] += 1
                start = perf_counter()
                packets = encode(frames, name, crf)
                ms = (perf_counter()-start)*1000
                size = sum(len(p)+LENGTH.size for p in packets)
                if self.size + size > self.limits['cache_bytes']:
                    raise BufferError('cache_bytes')
                db = quality(frames, list(decode(name, packets)))
                if name == 'exact':
                    check(math.isinf(db), 'lossless mismatch')
                self.outputs[key] = Output(packets, size, db, round(ms, 3))
                self.size += size
                self.stats['peak_bytes'] = max(self.stats['peak_bytes'], self.size)
            out = self.outputs[key]
            if out.db >= (math.inf if ui else floor):
                choices.append((out.size, key))
            else:
                self.stats['quality_rejections'] += 1
        if not choices:
            raise ValueError('quality')
        ticket = generation, min(choices)[1]
        self.pending.setdefault(viewer, {})[tile] = ticket
        return ticket

    def deliver(self, viewer, tickets):
        grant = self.grants.get(viewer)
        pending = self.pending.get(viewer, {})
        if not grant or not pending or tickets != list(pending.values()) or any(
                            token is not grant[3] or key[0] != grant[0] or key[3] not in grant[1]
                            for token, key in tickets):
            raise PermissionError(viewer)
        outputs = [self.outputs[key] for _, key in tickets]
        size = sum(o.size for o in outputs)
        if self.used[viewer]+size > self.limits['viewer_bytes']:
            raise BufferError('viewer_bytes')
        self.used[viewer] += size
        del self.pending[viewer]
        self.stats['delivered_bytes'] += size
        return outputs


def expect(error, fn, *args):
    try:
        fn(*args)
    except error:
        return
    raise AssertionError(f'expected {error}')


def limits_test():
    frames = [source(0, True)]*N
    for limit in LIMITS:
        pool = Pool(**{limit: 0})
        args = 'test', 'room', {'exact'}, 40
        if limit == 'viewers':
            expect(BufferError, pool.grant, *args)
            continue
        pool.grant(*args)
        args = 'test', 0, 0, frames, True
        if limit == 'viewer_bytes':
            expect(BufferError, pool.deliver, 'test', [pool.plan(*args)])
            check(not pool.used, limit)
        else:
            expect(BufferError, pool.plan, *args)
            check(not pool.outputs, limit)
    pool = Pool()
    pool.grant('test', 'room', {'avc'}, 90)
    expect(ValueError, pool.plan, 'test', 0, 0, frames, True)


def join(tiles):
    return [b''.join(frame[y*W:y*W+W] for y in range(H) for frame in pair)
            for pair in zip(*tiles, strict=True)]


def run():
    limits_test()
    pool = Pool()
    all_modes = set(CODECS) | {'exact'}
    pool.grant('a', 'main', all_modes, 32)
    pool.grant('b', 'main', all_modes, 32)
    pool.grant('c', 'main', {'avc', 'exact'}, 35)
    pool.grant('d', 'private', all_modes, 32)
    results = []
    for g in range(4):
        pool.reset()
        ui = g % 2
        tiles = [[source(g*N+i, j == ui) for i in range(N)] for j in range(2)]
        plans = {v: [pool.plan(v, g, j, frames, j == ui) for j, frames in enumerate(tiles)]
                 for v in pool.grants}
        expect(PermissionError, pool.deliver, 'd', plans['a'])
        expect(PermissionError, pool.deliver, 'c', plans['a'])
        if g == 2:
            pool.revoke('b')
            expect(PermissionError, pool.deliver, 'b', plans['b'])
            pool.grant('b', 'main', all_modes, 32)
            expect(PermissionError, pool.deliver, 'b', plans['b'])
            pool.revoke('b')
            del plans['b']
        delivered = {}
        viewers = {}
        for v, tickets in plans.items():
            outputs = delivered[v] = pool.deliver(v, tickets)
            expect(PermissionError, pool.deliver, v, tickets)
            modes = [key[3:] for _, key in tickets]
            check(modes[ui][0] == 'exact' and modes[1-ui][0] in CODECS, 'expected mixed picture')
            decoded = [list(decode(mode[0], out.packets)) for mode, out in zip(modes, outputs)]
            check(decoded[ui] == tiles[ui], 'UI corruption')
            db = quality(tiles[1-ui], decoded[1-ui])
            check(db >= pool.grants[v][2], 'motion quality')
            composite = quality(join(tiles), join(decoded))
            viewers[v] = dict(modes=modes, bytes=pool.used[v], motion_db=display(db),
                              picture_db=display(composite), ui_exact=True)
        for j in range(2):
            if 'b' in delivered:
                check(delivered['a'][j] is delivered['b'][j], 'missed reuse')
                pool.stats['shared_winners'] += 1
            check(delivered['a'][j] is not delivered['d'][j], 'scope leak')
        candidates = [dict(tile=j, codec=name, crf=crf, bytes=o.size, worst_db=display(o.db),
                           encode_ms=o.encode_ms) for (scope, _, j, name, crf), o in pool.outputs.items()
                      if scope == 'main']
        pool.revoke('d')
        check(all(k[0] == 'main' for k in pool.outputs), 'scope eviction')
        pool.grant('d', 'private', all_modes, 32)
        results.append(dict(group=g, ui_tile=ui, viewers=viewers, main_candidates=candidates))
    return dict(pyav=av.__version__, limits=LIMITS, stats=pool.stats, groups=results,
                checks=['resource limits', 'quality refusal', 'scope isolation', 'reuse',
                        'revocation', 'stale grant', 'ticket replay', 'scope eviction', 'mixed playback'])


if __name__ == '__main__':
    result = run()
    Path('/tmp/opencode/ov-regional-results.json').write_text(json.dumps(result, indent=2)+'\n')
    print(result['stats'])
    for group in result['groups']:
        print(group['group'], group['viewers']['a'])
